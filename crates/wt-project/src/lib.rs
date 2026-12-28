//! War Thunder Skin Studio project model: multi-part TextureSlots, non-destructive layers
//! (Factory Base, Paint, 3D/2D Decal Projection, Procedural Camo), 3D raycast painting with
//! X=0 symmetry, multi-variant `.blk` management, and `.wtskin` / `UserSkins/` export.

pub mod bake;
pub mod damage;
pub mod shape;
pub mod text;
pub use bake::{BakedMeshMaps, bake_slot_mesh_maps};
pub use damage::{DamageMaps, DamageSettings, generate_damage_maps};
pub use shape::{
    ShapeBorderJoin, ShapeFillKind, ShapeImageFit, VectorShapeKind, VectorShapeSpec,
    VectorShapeStyle, render_line_rgba, render_shape_rgba, render_shape_spec_rgba,
};
pub use text::{TextAlign, TextStyle, available_font_presets, render_text_rgba};

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use glam::{Vec2, Vec3};
use image::{ImageFormat, RgbaImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use texturecraft_geom::{Bvh, Mesh, Ray, primitives};
use wt_blk::{
    BlkDocument, BlkItem, MappingKind, SkinFolder, SkinVehicleKind, TextureMapping, TextureRole,
    VehiclePart,
};
use wt_dagor_pbr::{blend_rnm_normals, pack_dagor_normal, unpack_dagor_normal};
use wt_dds::{ExportOptions, RgbaTexture, read_texture, write_texture};
use wt_model_bridge::{MaterialAlphaMode, VehicleMaterialSlot, VehiclePack, load_external_mesh};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Live tank camo compositor preview parameters (matches War Thunder hangar sliders).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TankCamoPreviewParams {
    pub enabled: bool,
    /// Camouflage scale (War Thunder hangar slider range ~0.5..=2.0).
    pub scale: f32,
    /// Camouflage rotation in degrees (-180..=180).
    pub rotation_deg: f32,
    /// Camouflage wear / condition (0.0 = factory fresh, 1.0 = heavily worn).
    pub wear: f32,
}

impl Default for TankCamoPreviewParams {
    fn default() -> Self {
        Self {
            enabled: true,
            scale: 1.0,
            rotation_deg: 0.0,
            wear: 0.15,
        }
    }
}

/// Active PBR brush configuration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BrushSettings {
    /// Brush radius in UV space (0.00025..=0.25).
    pub radius_uv: f32,
    /// Edge hardness (0.0 = soft airbrush, 1.0 = crisp hard edge).
    pub hardness: f32,
    /// Stroke opacity (0.0..=1.0).
    pub opacity: f32,
    pub paint_color: bool,
    pub color: [u8; 3],
    pub paint_roughness: bool,
    /// Roughness (`0` = glossy, `255` = matte).
    pub roughness: u8,
    pub paint_metallic: bool,
    /// Metallic (`0` = painted dielectric, `255` = bare metal).
    pub metallic: u8,
    pub paint_camo_mask: bool,
    /// Tank `_c` alpha (`0` = block tileable camo so custom paint shows, `255` = let camo bleed through).
    pub camo_passthrough: u8,
    /// Mirror strokes across the vehicle's longitudinal axis (`X = 0`) in 3D mode.
    pub symmetry_x: bool,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            radius_uv: 0.02,
            hardness: 0.75,
            opacity: 1.0,
            paint_color: true,
            color: [220, 60, 50],
            paint_roughness: false,
            roughness: 180,
            paint_metallic: false,
            metallic: 0,
            paint_camo_mask: true,
            camo_passthrough: 0,
            symmetry_x: true,
        }
    }
}

/// Built-in procedural camouflage presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CamoPreset {
    Splinter,
    GermanThreeTone,
    AmbushDots,
    WinterWhitewash,
    DigitalUrban,
}

impl CamoPreset {
    pub const ALL: [Self; 5] = [
        Self::Splinter,
        Self::GermanThreeTone,
        Self::AmbushDots,
        Self::WinterWhitewash,
        Self::DigitalUrban,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Splinter => "Splinter Geometric",
            Self::GermanThreeTone => "3-Tone Woodland",
            Self::AmbushDots => "Ambush Hinterhalt",
            Self::WinterWhitewash => "Winter Whitewash",
            Self::DigitalUrban => "Digital Tactical",
        }
    }
}

/// Smart weathering presets driven by baked vehicle mesh maps (AO, Curvature, Height, Up-Normal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatheringKind {
    /// Curvature-driven bare-metal chipping along armor & leading edges (Metallic -> bare steel, low Roughness).
    EdgeMetalChipping,
    /// Ambient-occlusion crevice grime, oil streaks, and recessed panel dirt.
    PanelCreviceGrime,
    /// Lower-hull & fender mud/dust accumulation driven by world height & surface normal.
    LowerHullMud,
    /// Top-facing dust, frost, or faded sun-bleached patina driven by upward world normal.
    TopDustSnow,
}

impl WeatheringKind {
    pub const ALL: [Self; 4] = [
        Self::EdgeMetalChipping,
        Self::PanelCreviceGrime,
        Self::LowerHullMud,
        Self::TopDustSnow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::EdgeMetalChipping => "Bare-Metal Edge Chipping",
            Self::PanelCreviceGrime => "Crevice Grime (AO)",
            Self::LowerHullMud => "Lower-Hull Mud & Dust",
            Self::TopDustSnow => "Top Dust / Frost",
        }
    }

    pub fn default_color(self) -> [u8; 3] {
        match self {
            Self::EdgeMetalChipping => [175, 178, 182],
            Self::PanelCreviceGrime => [34, 30, 26],
            Self::LowerHullMud => [96, 76, 54],
            Self::TopDustSnow => [210, 206, 196],
        }
    }
}

/// A non-destructive layer inside a [`TextureSlot`].
#[derive(Debug, Clone)]
pub enum SkinLayerKind {
    /// Freehand raster PBR paint layer (RGBA color + optional roughness/metallic/camo-mask).
    Paint {
        /// RGBA8: RGB = sRGB paint color, A = paint opacity mask.
        color_rgba: Vec<u8>,
        /// Optional per-pixel roughness override (alpha channel of `roughness_ra` stores strength).
        roughness_ra: Vec<u8>,
        /// Optional per-pixel metallic override (alpha channel of `metallic_ma` stores strength).
        metallic_ma: Vec<u8>,
        /// Optional per-pixel tank camo passthrough override (value, strength).
        camo_mask_ca: Vec<u8>,
    },
    /// Non-destructive 2D UV-space image/decal sticker (fast UV editing).
    Decal {
        source_name: String,
        image: Arc<RgbaTexture>,
        /// UV center of the decal (`0..=1`).
        center_uv: [f32; 2],
        /// Width & height in UV units.
        scale_uv: [f32; 2],
        /// Rotation in degrees.
        rotation_deg: f32,
        /// Automatically set tank `_c` alpha to `0` (block camo) wherever decal alpha > 0.
        block_tank_camo: bool,
        /// Optional glossiness/roughness override on sticker (e.g., glossy vinyl decal on matte paint).
        override_roughness: Option<u8>,
        override_metallic: Option<u8>,
        /// Optional non-destructive vector shape spec for live fill/border editing & aspect re-rasterization.
        shape_spec: Option<VectorShapeSpec>,
    },
    /// True 3D world-space frustum decal projection across UV seams & curved armor/wings.
    ProjectedDecal3D {
        /// Optional shared group ID linking this decal across multiple vehicle parts (e.g., hull + turret).
        group_id: Option<u64>,
        source_name: String,
        image: Arc<RgbaTexture>,
        /// World-space anchor point on the vehicle surface.
        origin: [f32; 3],
        /// Outward projection surface normal.
        normal: [f32; 3],
        /// Orthonormal tangent axes on the decal plane.
        right: [f32; 3],
        up: [f32; 3],
        /// Physical width & height in world units (meters on extracted WT vehicles).
        size_m: [f32; 2],
        /// Projection depth tolerance along `normal` (prevents bleed onto opposite wing/hull).
        depth_m: f32,
        /// Maximum angle between surface normal and projection normal (degrees).
        angle_cutoff_deg: f32,
        /// In-plane rotation (degrees).
        rotation_deg: f32,
        /// Simultaneously mirror projection across vehicle symmetry plane (`Z = 0` on `.wtveh`, `X = 0` otherwise).
        mirror_x: bool,
        /// When `true`, mirror across `Z = 0` (Dagor `.wtveh` left/right axis); otherwise `X = 0`.
        mirror_axis_z: bool,
        /// Automatically set tank `_c` alpha to `0` (block camo) wherever decal alpha > 0.
        block_tank_camo: bool,
        override_roughness: Option<u8>,
        override_metallic: Option<u8>,
        /// Optional non-destructive vector shape spec for live fill/border editing & aspect re-rasterization.
        shape_spec: Option<VectorShapeSpec>,
    },
    /// Procedural camouflage fill layer (2D UV or seamless 3D world-space tri-planar).
    ProceduralCamo {
        preset: CamoPreset,
        scale: f32,
        seed: u32,
        block_tank_camo: bool,
        triplanar_3d: bool,
    },
    /// Mesh-map-driven smart weathering layer (AO / Curvature / Height / Up-Normal).
    SmartWeathering {
        kind: WeatheringKind,
        intensity: f32,
        threshold: f32,
        color: [u8; 3],
        block_tank_camo: bool,
    },
}

/// Paint.NET-style layer blend modes for non-destructive compositing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LayerBlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
}

impl LayerBlendMode {
    pub const ALL: [Self; 6] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
        }
    }
}

/// Geometric shape kinds for the Paint.NET-style Shape tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShapeKind {
    Rectangle,
    Ellipse,
}

impl ShapeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
        }
    }
}

#[inline]
fn blend_channel(mode: LayerBlendMode, bg_u8: u8, fg_u8: u8, alpha: f32) -> u8 {
    let b = f32::from(bg_u8) / 255.0;
    let f = f32::from(fg_u8) / 255.0;
    let blended = match mode {
        LayerBlendMode::Normal => f,
        LayerBlendMode::Multiply => b * f,
        LayerBlendMode::Screen => 1.0 - (1.0 - b) * (1.0 - f),
        LayerBlendMode::Overlay => {
            if b < 0.5 {
                2.0 * b * f
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - f)
            }
        }
        LayerBlendMode::Darken => b.min(f),
        LayerBlendMode::Lighten => b.max(f),
    };
    let out = b + (blended - b) * alpha;
    (out * 255.0).round().clamp(0.0, 255.0) as u8
}

#[derive(Debug, Clone)]
pub struct SkinLayer {
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend_mode: LayerBlendMode,
    pub kind: SkinLayerKind,
}

impl SkinLayer {
    pub fn new_paint(name: impl Into<String>, width: u32, height: u32) -> Self {
        let px = (width as usize) * (height as usize);
        Self {
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: LayerBlendMode::Normal,
            kind: SkinLayerKind::Paint {
                color_rgba: vec![0u8; px * 4],
                roughness_ra: vec![0u8; px * 2],
                metallic_ma: vec![0u8; px * 2],
                camo_mask_ca: vec![0u8; px * 2],
            },
        }
    }

    pub fn new_decal(
        name: impl Into<String>,
        source_name: impl Into<String>,
        image: RgbaTexture,
        center_uv: [f32; 2],
    ) -> Self {
        let aspect = (image.width as f32 / image.height.max(1) as f32).clamp(0.1, 10.0);
        let h = 0.25;
        Self {
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: LayerBlendMode::Normal,
            kind: SkinLayerKind::Decal {
                source_name: source_name.into(),
                image: Arc::new(image),
                center_uv,
                scale_uv: [h * aspect, h],
                rotation_deg: 0.0,
                block_tank_camo: true,
                override_roughness: None,
                override_metallic: None,
                shape_spec: None,
            },
        }
    }

    pub fn new_projected_decal_3d(
        name: impl Into<String>,
        source_name: impl Into<String>,
        image: RgbaTexture,
        origin: Vec3,
        normal: Vec3,
        size_scale: f32,
        mirror_x: bool,
        group_id: Option<u64>,
    ) -> Self {
        let n = normal.normalize_or(Vec3::Y);
        let ref_up = if n.y.abs() < 0.92 { Vec3::Y } else { Vec3::Z };
        let right = ref_up.cross(n).normalize_or(Vec3::X);
        let up = n.cross(right).normalize_or(Vec3::Y);
        let aspect = (image.width as f32 / image.height.max(1) as f32).clamp(0.1, 10.0);
        let h = size_scale.max(0.05);
        Self {
            name: name.into(),
            visible: true,
            opacity: 1.0,
            blend_mode: LayerBlendMode::Normal,
            kind: SkinLayerKind::ProjectedDecal3D {
                group_id,
                source_name: source_name.into(),
                image: Arc::new(image),
                origin: origin.to_array(),
                normal: n.to_array(),
                right: right.to_array(),
                up: up.to_array(),
                size_m: [h * aspect, h],
                depth_m: (h * 0.28).clamp(0.14, 0.55),
                angle_cutoff_deg: 64.0,
                rotation_deg: 0.0,
                mirror_x,
                mirror_axis_z: false,
                block_tank_camo: true,
                override_roughness: None,
                override_metallic: None,
                shape_spec: None,
            },
        }
    }

    pub fn new_procedural_camo(preset: CamoPreset) -> Self {
        Self {
            name: format!("Camo: {}", preset.label()),
            visible: true,
            opacity: 1.0,
            blend_mode: LayerBlendMode::Normal,
            kind: SkinLayerKind::ProceduralCamo {
                preset,
                scale: 6.0,
                seed: 42,
                block_tank_camo: true,
                triplanar_3d: false,
            },
        }
    }

    pub fn new_smart_weathering(kind: WeatheringKind) -> Self {
        Self {
            name: format!("Weathering: {}", kind.label()),
            visible: true,
            opacity: 0.85,
            blend_mode: LayerBlendMode::Normal,
            kind: SkinLayerKind::SmartWeathering {
                kind,
                intensity: 0.8,
                threshold: 0.55,
                color: kind.default_color(),
                block_tank_camo: kind == WeatheringKind::LowerHullMud,
            },
        }
    }
}

/// Axis-aligned pixel rectangle `[x0..x1, y0..y1]` used for zero-lag partial recompositing
/// and partial GPU texture/mipmap uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl DirtyRect {
    #[inline]
    pub fn new(x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            other
        } else if other.is_empty() {
            self
        } else {
            Self {
                x0: self.x0.min(other.x0),
                y0: self.y0.min(other.y0),
                x1: self.x1.max(other.x1),
                y1: self.y1.max(other.y1),
            }
        }
    }

    #[inline]
    pub fn clamp(self, w: u32, h: u32) -> Self {
        let x0 = self.x0.min(w);
        let y0 = self.y0.min(h);
        let x1 = self.x1.min(w).max(x0);
        let y1 = self.y1.min(h).max(y0);
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn area(&self) -> u64 {
        u64::from(self.x1.saturating_sub(self.x0)) * u64::from(self.y1.saturating_sub(self.y0))
    }
}

/// One editable War Thunder texture slot (e.g., Airframe `_c`+`_n`, Tank Body `_c`, Turret `_c`,
/// Gun `_c`, Jet Flame, Normal Detail, or Tank Camo Swatch).
#[derive(Debug, Clone)]
pub struct TextureSlot {
    pub id: String,
    pub label: String,
    pub part: VehiclePart,
    pub role: TextureRole,
    pub width: u32,
    pub height: u32,
    /// True for read-only stock vehicle part textures auto-loaded from a `.wtveh` pack
    /// (pylons, weapon pods, tracks, MG34) so they render accurately without polluting
    /// editable skin slots, `.wtskin` saves, or `UserSkins/` exports.
    pub is_stock_accessory: bool,
    /// Target `_c` (or standalone auxiliary) filename for export, e.g. `jas39c_c.dds`.
    pub color_filename: Option<String>,
    /// Target `_n` filename for export, e.g. `jas39c_n.dds`.
    pub normal_filename: Option<String>,
    /// Optional target `_c_dmg` filename for battle-damage export, e.g. `saab_ja37di_c_dmg.dds`.
    pub damage_color_filename: Option<String>,
    /// Optional target `_n_dmg` filename for battle-damage export, e.g. `saab_ja37di_n_dmg.dds`.
    pub damage_normal_filename: Option<String>,
    /// Optional factory/imported `*_c_dmg` texture used as damage mask source.
    pub factory_damage_color: Option<Arc<RgbaTexture>>,
    /// Optional factory/imported `*_n_dmg` texture used as dent/material delta source.
    pub factory_damage_normal: Option<Arc<RgbaTexture>>,
    /// Auto-generation settings for aircraft battle-damage skin textures (`_c_dmg` / `_n_dmg`).
    pub damage_settings: DamageSettings,
    /// Cached GPU-ready damaged preview buffers.
    pub damage_preview: Option<DamageMaps>,
    /// Monotonically incremented whenever `damage_preview` is regenerated.
    pub damage_revision: u64,
    /// Keep factory `_n` rivets & panel lines preserved under painted layers.
    pub preserve_factory_normals: bool,

    // Base (Factory or imported WT Live) buffers
    pub base_albedo_rgba: Vec<u8>,
    pub base_roughness: Vec<u8>,
    pub base_metallic: Vec<u8>,
    pub base_normal_gl_rgb: Vec<u8>,

    // Non-destructive authoring stack
    pub layers: Vec<SkinLayer>,
    pub active_layer: Option<usize>,

    /// Optional baked AO / Curvature / Height / WorldPos maps for 3D projection & smart weathering.
    pub baked_maps: Option<BakedMeshMaps>,

    // Flattened GPU-ready buffers
    pub composited_albedo_rgba: Vec<u8>,
    /// Packed GPU metallic-roughness RGBA8: R=0, G=roughness, B=metallic, A=255.
    pub composited_mr_rgba: Vec<u8>,
    /// OpenGL tangent normal RGBA8 (`+Y` up).
    pub composited_normal_gl_rgba: Vec<u8>,
    /// Monotonically incremented whenever composited buffers change (triggers GPU upload).
    pub revision: u64,
    /// Monotonically incremented only when roughness/metallic buffers change.
    pub mr_revision: u64,
    /// Monotonically incremented only when tangent-space normals are recomputed.
    pub normal_revision: u64,
    /// Bounded ring of `(revision, DirtyRect)` entries for incremental partial GPU/UV uploads.
    pub dirty_history: Vec<(u64, DirtyRect)>,
}

impl TextureSlot {
    pub fn from_base_textures(
        id: String,
        label: String,
        part: VehiclePart,
        role: TextureRole,
        color: Option<&RgbaTexture>,
        packed_normal: Option<&RgbaTexture>,
        color_filename: Option<String>,
        normal_filename: Option<String>,
    ) -> Self {
        let (width, height) = color
            .map(|c| (c.width, c.height))
            .or_else(|| packed_normal.map(|n| (n.width, n.height)))
            .unwrap_or((1024, 1024));
        let px = (width as usize) * (height as usize);

        let base_albedo_rgba = match color {
            Some(c) if c.width == width && c.height == height => c.data.clone(),
            _ => {
                let mut v = vec![0u8; px * 4];
                for chunk in v.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&[110, 118, 108, 255]);
                }
                v
            }
        };

        let (base_roughness, base_metallic, base_normal_gl_rgb) = match packed_normal {
            Some(n) if n.width == width && n.height == height => {
                let unpacked = unpack_dagor_normal(n);
                (
                    unpacked.roughness,
                    unpacked.metallic,
                    unpacked.normal_gl_rgb,
                )
            }
            _ => {
                let mut nrm = vec![0u8; px * 3];
                for chunk in nrm.chunks_exact_mut(3) {
                    chunk.copy_from_slice(&[128, 128, 255]);
                }
                (vec![190u8; px], vec![0u8; px], nrm)
            }
        };

        let mut slot = Self {
            id,
            label,
            part,
            role,
            width,
            height,
            color_filename,
            normal_filename,
            damage_color_filename: None,
            damage_normal_filename: None,
            factory_damage_color: None,
            factory_damage_normal: None,
            damage_settings: DamageSettings::default(),
            damage_preview: None,
            damage_revision: 0,
            is_stock_accessory: false,
            preserve_factory_normals: true,
            base_albedo_rgba,
            base_roughness,
            base_metallic,
            base_normal_gl_rgb,
            layers: vec![SkinLayer::new_paint("Paint Layer 1", width, height)],
            active_layer: Some(0),
            baked_maps: None,
            composited_albedo_rgba: vec![0u8; px * 4],
            composited_mr_rgba: vec![0u8; px * 4],
            composited_normal_gl_rgba: vec![0u8; px * 4],
            revision: 0,
            mr_revision: 0,
            normal_revision: 0,
            dirty_history: Vec::new(),
        };
        slot.recomposite();
        slot
    }

    /// Return the union of all dirty rects recorded for revisions `(prev_revision + 1)..=self.revision`.
    /// Returns `None` if no changes occurred or if a full upload is required.
    pub fn dirty_rect_since(&self, prev_revision: u64) -> Option<DirtyRect> {
        if prev_revision >= self.revision || self.dirty_history.is_empty() {
            return None;
        }
        let mut union: Option<DirtyRect> = None;
        let mut expected = prev_revision + 1;
        for &(rev, rect) in &self.dirty_history {
            if rev < expected {
                continue;
            }
            if rev != expected {
                return None;
            }
            union = Some(match union {
                Some(u) => u.union(rect),
                None => rect,
            });
            expected += 1;
        }
        if expected == self.revision + 1 {
            union
        } else {
            None
        }
    }

    /// Re-evaluate the entire non-destructive layer stack into GPU-ready buffers.
    pub fn recomposite(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        let px = w * h;

        let mut albedo = self.base_albedo_rgba.clone();
        let mut roughness = self.base_roughness.clone();
        let mut metallic = self.base_metallic.clone();
        let normal_gl = if self.preserve_factory_normals {
            self.base_normal_gl_rgb.clone()
        } else {
            let mut flat = vec![0u8; px * 3];
            for c in flat.chunks_exact_mut(3) {
                c.copy_from_slice(&[128, 128, 255]);
            }
            flat
        };

        for layer in &self.layers {
            if !layer.visible || layer.opacity <= 0.001 {
                continue;
            }
            let op = layer.opacity.clamp(0.0, 1.0);
            let mode = layer.blend_mode;
            match &layer.kind {
                SkinLayerKind::Paint {
                    color_rgba,
                    roughness_ra,
                    metallic_ma,
                    camo_mask_ca,
                } => {
                    albedo
                        .par_chunks_exact_mut(4)
                        .zip(roughness.par_iter_mut())
                        .zip(metallic.par_iter_mut())
                        .enumerate()
                        .for_each(|(i, ((dst_c, dst_r), dst_m))| {
                            let src = &color_rgba[i * 4..i * 4 + 4];
                            let a = (f32::from(src[3]) / 255.0) * op;
                            if a > 0.0 {
                                for k in 0..3 {
                                    dst_c[k] = blend_channel(mode, dst_c[k], src[k], a);
                                }
                            }
                            let ra = (f32::from(roughness_ra[i * 2 + 1]) / 255.0) * op;
                            if ra > 0.0 {
                                let bg = f32::from(*dst_r);
                                let fg = f32::from(roughness_ra[i * 2]);
                                *dst_r = (bg + (fg - bg) * ra).round() as u8;
                            }
                            let ma = (f32::from(metallic_ma[i * 2 + 1]) / 255.0) * op;
                            if ma > 0.0 {
                                let bg = f32::from(*dst_m);
                                let fg = f32::from(metallic_ma[i * 2]);
                                *dst_m = (bg + (fg - bg) * ma).round() as u8;
                            }
                            let ca = (f32::from(camo_mask_ca[i * 2 + 1]) / 255.0) * op;
                            if ca > 0.0 {
                                let bg = f32::from(dst_c[3]);
                                let fg = f32::from(camo_mask_ca[i * 2]);
                                dst_c[3] = (bg + (fg - bg) * ca).round() as u8;
                            }
                        });
                }
                SkinLayerKind::Decal {
                    image,
                    center_uv,
                    scale_uv,
                    rotation_deg,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } => {
                    let sx = scale_uv[0].max(0.001);
                    let sy = scale_uv[1].max(0.001);
                    let rad = -rotation_deg.to_radians();
                    let (sin_r, cos_r) = rad.sin_cos();
                    let cx = center_uv[0];
                    let cy = center_uv[1];
                    let iw = image.width as f32;
                    let ih = image.height as f32;

                    // Compute conservative UV bounding box to keep 4K decal compositing super fast
                    let bound = (sx.hypot(sy) * 0.52).min(1.0);
                    let x0 = (((cx - bound).clamp(0.0, 1.0)) * w as f32).floor() as usize;
                    let x1 = (((cx + bound).clamp(0.0, 1.0)) * w as f32).ceil() as usize;
                    let y0 = (((cy - bound).clamp(0.0, 1.0)) * h as f32).floor() as usize;
                    let y1 = (((cy + bound).clamp(0.0, 1.0)) * h as f32).ceil() as usize;
                    let du = (iw / (sx * w as f32)).max(0.0);
                    let dv = (ih / (sy * h as f32)).max(0.0);
                    let use_supersample = du > 1.3 || dv > 1.3;

                    for y in y0..y1.min(h) {
                        let v = (y as f32 + 0.5) / h as f32;
                        let dy = v - cy;
                        for x in x0..x1.min(w) {
                            let u = (x as f32 + 0.5) / w as f32;
                            let dx = u - cx;
                            let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                            let ly = (dx * sin_r + dy * cos_r) / sy + 0.5;
                            if !(0.0..1.0).contains(&lx) || !(0.0..1.0).contains(&ly) {
                                continue;
                            }
                            let sample = if use_supersample {
                                sample_decal_supersampled(
                                    image,
                                    lx * iw - 0.5,
                                    ly * ih - 0.5,
                                    du,
                                    dv,
                                )
                            } else {
                                sample_bilinear_rgba(image, lx * iw - 0.5, ly * ih - 0.5)
                            };
                            let a = (f32::from(sample[3]) / 255.0) * op;
                            if a <= 0.001 {
                                continue;
                            }
                            let idx = y * w + x;
                            let dst = &mut albedo[idx * 4..idx * 4 + 4];
                            for k in 0..3 {
                                dst[k] = blend_channel(mode, dst[k], sample[k], a);
                            }
                            if *block_tank_camo {
                                // Tank _c alpha = 0 blocks tileable camo so custom decal stays crisp
                                let bg = f32::from(dst[3]);
                                dst[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            if let Some(r) = *override_roughness {
                                let bg = f32::from(roughness[idx]);
                                roughness[idx] = (bg + (f32::from(r) - bg) * a).round() as u8;
                            }
                            if let Some(m) = *override_metallic {
                                let bg = f32::from(metallic[idx]);
                                metallic[idx] = (bg + (f32::from(m) - bg) * a).round() as u8;
                            }
                        }
                    }
                }
                SkinLayerKind::ProjectedDecal3D {
                    image,
                    origin,
                    normal,
                    right,
                    up,
                    size_m,
                    depth_m,
                    angle_cutoff_deg,
                    rotation_deg,
                    mirror_x,
                    mirror_axis_z,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } => {
                    let Some(maps) = self.baked_maps.as_ref() else {
                        continue;
                    };
                    let orig = Vec3::from_array(*origin);
                    let nrm = Vec3::from_array(*normal).normalize_or(Vec3::Y);
                    let r_axis = Vec3::from_array(*right).normalize_or(Vec3::X);
                    let u_axis = Vec3::from_array(*up).normalize_or(Vec3::Y);
                    let sx = size_m[0].max(0.001);
                    let sy = size_m[1].max(0.001);
                    let depth = (*depth_m).max(0.02);
                    let min_dot = angle_cutoff_deg.clamp(5.0, 90.0).to_radians().cos();
                    let angle_hi = (min_dot + 0.04).min(1.0);
                    let depth_lo = depth * 0.96;
                    let (sin_r, cos_r) = (-rotation_deg.to_radians()).sin_cos();
                    let iw = image.width as f32;
                    let ih = image.height as f32;
                    let inv_w = 1.0 / w as f32;
                    let inv_h = 1.0 / h as f32;
                    let mirror = *mirror_x;
                    let axis_z = *mirror_axis_z;
                    let block = *block_tank_camo;
                    let ov_r = *override_roughness;
                    let ov_m = *override_metallic;
                    let mirror_vec = |v: Vec3| -> Vec3 {
                        if axis_z {
                            Vec3::new(v.x, v.y, -v.z)
                        } else {
                            Vec3::new(-v.x, v.y, v.z)
                        }
                    };

                    let smoothstep = |edge0: f32, edge1: f32, x: f32| -> f32 {
                        if edge1 <= edge0 {
                            return if x >= edge1 { 1.0 } else { 0.0 };
                        }
                        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    };

                    let eval_premul = |p: Vec3, n: Vec3| -> [f32; 4] {
                        let nd = n.dot(nrm);
                        if nd < min_dot {
                            return [0.0; 4];
                        }
                        let rel = p - orig;
                        let dz = rel.dot(nrm).abs();
                        if dz > depth {
                            return [0.0; 4];
                        }
                        let dx = rel.dot(r_axis);
                        let dy = rel.dot(u_axis);
                        let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                        let ly = -(dx * sin_r + dy * cos_r) / sy + 0.5;
                        if !(0.0..1.0).contains(&lx) || !(0.0..1.0).contains(&ly) {
                            return [0.0; 4];
                        }
                        let angle_fade = smoothstep(min_dot, angle_hi, nd);
                        let depth_fade = 1.0 - smoothstep(depth_lo, depth, dz);
                        let fade = angle_fade * depth_fade;
                        if fade <= 1e-4 {
                            return [0.0; 4];
                        }
                        let s = sample_bilinear_rgba(image, lx * iw - 0.5, ly * ih - 0.5);
                        let a = (f32::from(s[3]) / 255.0) * fade;
                        [
                            f32::from(s[0]) * a,
                            f32::from(s[1]) * a,
                            f32::from(s[2]) * a,
                            a,
                        ]
                    };

                    let in_relaxed_frustum = |p: Vec3, n: Vec3| -> bool {
                        let nd = n.dot(nrm);
                        if nd < min_dot - 0.12 {
                            return false;
                        }
                        let rel = p - orig;
                        if rel.dot(nrm).abs() > depth * 1.15 {
                            return false;
                        }
                        let dx = rel.dot(r_axis);
                        let dy = rel.dot(u_axis);
                        let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                        let ly = -(dx * sin_r + dy * cos_r) / sy + 0.5;
                        (-0.08..=1.08).contains(&lx) && (-0.08..=1.08).contains(&ly)
                    };

                    let max_r = (sx * 0.55).hypot(sy * 0.55).hypot(depth * 1.15)
                        + maps.seam_threshold * 1.5;
                    let max_r_sq = max_r * max_r;

                    albedo
                        .par_chunks_exact_mut(4)
                        .zip(roughness.par_iter_mut())
                        .zip(metallic.par_iter_mut())
                        .enumerate()
                        .for_each(|(i, ((dst_c, dst_r), dst_m))| {
                            let fx = (i % w) as f32 + 0.5;
                            let fy = (i / w) as f32 + 0.5;
                            let u = fx * inv_w;
                            let v = fy * inv_h;
                            // Ultra-fast bounding-sphere early-out skips ~95% of 4K texels in 1 lookup
                            let Some(fast_p) = maps.sample_world_fast(u, v) else {
                                return;
                            };
                            if (fast_p - orig).length_squared() > max_r_sq {
                                if !mirror {
                                    return;
                                }
                                let fast_mp = mirror_vec(fast_p);
                                if (fast_mp - orig).length_squared() > max_r_sq {
                                    return;
                                }
                            }
                            let Some((cwp, cwn)) = maps.sample_world(u, v) else {
                                return;
                            };

                            // Fast center-texel reject for pixels far from the decal frustum
                            if !mirror && !in_relaxed_frustum(cwp, cwn) {
                                return;
                            }
                            if mirror {
                                let mp = mirror_vec(cwp);
                                let mn = mirror_vec(cwn);
                                if !in_relaxed_frustum(cwp, cwn) && !in_relaxed_frustum(mp, mn) {
                                    return;
                                }
                            }

                            // 2x2 sub-texel supersampling for crisp, alias-free text & outlines
                            const SUB_OFFSETS: [(f32, f32); 4] =
                                [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)];
                            let mut acc = [0.0f32; 4];
                            for (ox, oy) in SUB_OFFSETS {
                                let su = (fx + ox) * inv_w;
                                let sv = (fy + oy) * inv_h;
                                let Some((wp, wn)) = maps.sample_world(su, sv) else {
                                    continue;
                                };
                                let mut sp = eval_premul(wp, wn);
                                if sp[3] < 1e-4 && mirror {
                                    let mp = mirror_vec(wp);
                                    let mn = mirror_vec(wn);
                                    sp = eval_premul(mp, mn);
                                }
                                acc[0] += sp[0];
                                acc[1] += sp[1];
                                acc[2] += sp[2];
                                acc[3] += sp[3];
                            }

                            let avg_a = acc[3] * 0.25;
                            let a = avg_a * op;
                            if a <= 0.001 {
                                return;
                            }
                            let inv_a = 1.0 / acc[3].max(1e-5);
                            let sample_rgb = [
                                (acc[0] * inv_a).round().clamp(0.0, 255.0) as u8,
                                (acc[1] * inv_a).round().clamp(0.0, 255.0) as u8,
                                (acc[2] * inv_a).round().clamp(0.0, 255.0) as u8,
                            ];
                            for k in 0..3 {
                                dst_c[k] = blend_channel(mode, dst_c[k], sample_rgb[k], a);
                            }
                            if block {
                                let bg = f32::from(dst_c[3]);
                                dst_c[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            if let Some(r) = ov_r {
                                let bg = f32::from(*dst_r);
                                *dst_r = (bg + (f32::from(r) - bg) * a).round() as u8;
                            }
                            if let Some(m) = ov_m {
                                let bg = f32::from(*dst_m);
                                *dst_m = (bg + (f32::from(m) - bg) * a).round() as u8;
                            }
                        });
                }
                SkinLayerKind::ProceduralCamo {
                    preset,
                    scale,
                    seed,
                    block_tank_camo,
                    triplanar_3d,
                } => {
                    let scale = (*scale).max(0.5);
                    let seed = *seed;
                    let preset = *preset;
                    let block = *block_tank_camo;
                    let maps_opt = if *triplanar_3d {
                        self.baked_maps.as_ref()
                    } else {
                        None
                    };
                    albedo
                        .par_chunks_exact_mut(4)
                        .enumerate()
                        .for_each(|(i, dst)| {
                            let u = (i % w) as f32 / w as f32;
                            let v = (i / w) as f32 / h as f32;
                            let rgb = if let Some(maps) = maps_opt {
                                if let Some((wp, wn)) = maps.sample_world(u, v) {
                                    // Tri-planar projection using dominant world normal axis -> zero UV seams!
                                    let an = wn.abs();
                                    let (tx, ty) = if an.y >= an.x && an.y >= an.z {
                                        (wp.x, wp.z)
                                    } else if an.x >= an.z {
                                        (wp.z, wp.y)
                                    } else {
                                        (wp.x, wp.y)
                                    };
                                    eval_camo_preset(
                                        preset,
                                        tx * scale * 0.35,
                                        ty * scale * 0.35,
                                        seed,
                                    )
                                } else {
                                    eval_camo_preset(preset, u * scale, v * scale, seed)
                                }
                            } else {
                                eval_camo_preset(preset, u * scale, v * scale, seed)
                            };
                            for k in 0..3 {
                                dst[k] = blend_channel(mode, dst[k], rgb[k], op);
                            }
                            if block {
                                let bg = f32::from(dst[3]);
                                dst[3] = (bg * (1.0 - op)).round() as u8;
                            }
                        });
                }
                SkinLayerKind::SmartWeathering {
                    kind,
                    intensity,
                    threshold,
                    color,
                    block_tank_camo,
                } => {
                    let Some(maps) = self.baked_maps.as_ref() else {
                        continue;
                    };
                    let kind = *kind;
                    let intensity = intensity.clamp(0.0, 2.0);
                    let threshold = threshold.clamp(0.05, 0.95);
                    let col = *color;
                    let block = *block_tank_camo;

                    albedo
                        .par_chunks_exact_mut(4)
                        .zip(roughness.par_iter_mut())
                        .zip(metallic.par_iter_mut())
                        .enumerate()
                        .for_each(|(i, ((dst_c, dst_r), dst_m))| {
                            let u = ((i % w) as f32 + 0.5) / w as f32;
                            let v = ((i / w) as f32 + 0.5) / h as f32;
                            let (ao, curv, height_n, up_n) = maps.sample_maps(u, v);
                            let breakup = fbm(u * 24.0, v * 24.0, 777);

                            let mask = match kind {
                                WeatheringKind::EdgeMetalChipping => {
                                    // High convex curvature + noise breakup -> chipped bare steel edges
                                    let edge = ((curv - threshold) / (1.0 - threshold).max(0.05))
                                        .clamp(0.0, 1.0);
                                    ((edge * (0.45 + breakup * 0.9)) * intensity).clamp(0.0, 1.0)
                                }
                                WeatheringKind::PanelCreviceGrime => {
                                    // Low AO (crevices / recessed corners) -> dark grime
                                    let occ = (1.0 - ao - (1.0 - threshold) * 0.5)
                                        / (1.0 - (1.0 - threshold) * 0.5).max(0.05);
                                    (occ.clamp(0.0, 1.0) * (0.6 + breakup * 0.6) * intensity)
                                        .clamp(0.0, 1.0)
                                }
                                WeatheringKind::LowerHullMud => {
                                    // Low world height (tracks/lower glacis) + organic noise splatter
                                    let low = ((threshold - height_n) / threshold.max(0.05))
                                        .clamp(0.0, 1.0);
                                    let splatter = if breakup > 0.38 { 1.0 } else { breakup * 1.8 };
                                    (low * splatter * intensity).clamp(0.0, 1.0)
                                }
                                WeatheringKind::TopDustSnow => {
                                    // Upward-facing horizontal armor & wing decks
                                    let top = ((up_n - threshold * 0.6)
                                        / (1.0 - threshold * 0.6).max(0.05))
                                    .clamp(0.0, 1.0);
                                    (top * (0.5 + breakup * 0.7) * intensity).clamp(0.0, 1.0)
                                }
                            };

                            let a = (mask * op).clamp(0.0, 1.0);
                            if a <= 0.002 {
                                return;
                            }
                            for k in 0..3 {
                                dst_c[k] = blend_channel(mode, dst_c[k], col[k], a);
                            }
                            if block {
                                let bg = f32::from(dst_c[3]);
                                dst_c[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            match kind {
                                WeatheringKind::EdgeMetalChipping => {
                                    // Chipped steel is metallic & semi-gloss
                                    let bg_m = f32::from(*dst_m);
                                    *dst_m = (bg_m + (235.0 - bg_m) * a).round() as u8;
                                    let bg_r = f32::from(*dst_r);
                                    *dst_r = (bg_r + (75.0 - bg_r) * a).round() as u8;
                                }
                                WeatheringKind::LowerHullMud
                                | WeatheringKind::PanelCreviceGrime
                                | WeatheringKind::TopDustSnow => {
                                    // Dirt/mud/dust makes paint matte & non-metallic
                                    let bg_r = f32::from(*dst_r);
                                    *dst_r = (bg_r + (242.0 - bg_r) * a).round() as u8;
                                    let bg_m = f32::from(*dst_m);
                                    *dst_m = (bg_m * (1.0 - a)).round() as u8;
                                }
                            }
                        });
                }
            }
        }

        // Write flattened GPU textures
        self.composited_albedo_rgba = albedo;
        self.composited_mr_rgba.resize(px * 4, 0);
        self.composited_mr_rgba
            .par_chunks_exact_mut(4)
            .enumerate()
            .for_each(|(i, dst)| {
                dst[0] = 0;
                dst[1] = roughness[i];
                dst[2] = metallic[i];
                dst[3] = 255;
            });

        self.composited_normal_gl_rgba.resize(px * 4, 0);
        self.composited_normal_gl_rgba
            .par_chunks_exact_mut(4)
            .enumerate()
            .for_each(|(i, dst)| {
                let n = &normal_gl[i * 3..i * 3 + 3];
                dst[0] = n[0];
                dst[1] = n[1];
                dst[2] = n[2];
                dst[3] = 255;
            });

        self.dirty_history.clear();
        self.revision = self.revision.wrapping_add(1);
        self.mr_revision = self.mr_revision.wrapping_add(1);
        self.normal_revision = self.normal_revision.wrapping_add(1);
    }

    /// Fast partial recomposite restricted strictly to `rect`, keeping normals untouched and
    /// recording the dirty rect so the viewport and 2D UV preview only upload the changed region.
    pub fn recomposite_rect(&mut self, rect: DirtyRect, mr_changed: bool) {
        let w = self.width;
        let h = self.height;
        let r = rect.clamp(w, h);
        if r.is_empty() {
            return;
        }
        if r.area() * 2 >= u64::from(w) * u64::from(h) {
            self.recomposite();
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        let x0 = r.x0 as usize;
        let y0 = r.y0 as usize;
        let x1 = r.x1 as usize;
        let y1 = r.y1 as usize;
        let rw = x1 - x0;
        let rh = y1 - y0;
        let sub_px = rw * rh;

        let mut albedo = vec![0u8; sub_px * 4];
        let mut roughness = vec![0u8; sub_px];
        let mut metallic = vec![0u8; sub_px];
        for dy in 0..rh {
            let sy = y0 + dy;
            let src_start = sy * wu + x0;
            let dst_start = dy * rw;
            albedo[dst_start * 4..(dst_start + rw) * 4]
                .copy_from_slice(&self.base_albedo_rgba[src_start * 4..(src_start + rw) * 4]);
            roughness[dst_start..dst_start + rw]
                .copy_from_slice(&self.base_roughness[src_start..src_start + rw]);
            metallic[dst_start..dst_start + rw]
                .copy_from_slice(&self.base_metallic[src_start..src_start + rw]);
        }

        let mut any_mr_layer = mr_changed;

        for layer in &self.layers {
            if !layer.visible || layer.opacity <= 0.001 {
                continue;
            }
            let op = layer.opacity.clamp(0.0, 1.0);
            let mode = layer.blend_mode;
            match &layer.kind {
                SkinLayerKind::Paint {
                    color_rgba,
                    roughness_ra,
                    metallic_ma,
                    camo_mask_ca,
                } => {
                    for dy in 0..rh {
                        let sy = y0 + dy;
                        let row_src = sy * wu + x0;
                        let row_dst = dy * rw;
                        for dx in 0..rw {
                            let i = row_src + dx;
                            let o = row_dst + dx;
                            let src = &color_rgba[i * 4..i * 4 + 4];
                            let a = (f32::from(src[3]) / 255.0) * op;
                            if a > 0.0 {
                                let dst_c = &mut albedo[o * 4..o * 4 + 4];
                                for k in 0..3 {
                                    dst_c[k] = blend_channel(mode, dst_c[k], src[k], a);
                                }
                            }
                            let ra = (f32::from(roughness_ra[i * 2 + 1]) / 255.0) * op;
                            if ra > 0.0 {
                                let bg = f32::from(roughness[o]);
                                let fg = f32::from(roughness_ra[i * 2]);
                                roughness[o] = (bg + (fg - bg) * ra).round() as u8;
                                any_mr_layer = true;
                            }
                            let ma = (f32::from(metallic_ma[i * 2 + 1]) / 255.0) * op;
                            if ma > 0.0 {
                                let bg = f32::from(metallic[o]);
                                let fg = f32::from(metallic_ma[i * 2]);
                                metallic[o] = (bg + (fg - bg) * ma).round() as u8;
                                any_mr_layer = true;
                            }
                            let ca = (f32::from(camo_mask_ca[i * 2 + 1]) / 255.0) * op;
                            if ca > 0.0 {
                                let bg = f32::from(albedo[o * 4 + 3]);
                                let fg = f32::from(camo_mask_ca[i * 2]);
                                albedo[o * 4 + 3] = (bg + (fg - bg) * ca).round() as u8;
                            }
                        }
                    }
                }
                SkinLayerKind::Decal {
                    image,
                    center_uv,
                    scale_uv,
                    rotation_deg,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } => {
                    let sx = scale_uv[0].max(0.001);
                    let sy = scale_uv[1].max(0.001);
                    let rad = -rotation_deg.to_radians();
                    let (sin_r, cos_r) = rad.sin_cos();
                    let cx = center_uv[0];
                    let cy = center_uv[1];
                    let iw = image.width as f32;
                    let ih = image.height as f32;

                    let bound = (sx.hypot(sy) * 0.52).min(1.0);
                    let bx0 = (((cx - bound).clamp(0.0, 1.0)) * wu as f32).floor() as usize;
                    let bx1 = (((cx + bound).clamp(0.0, 1.0)) * wu as f32).ceil() as usize;
                    let by0 = (((cy - bound).clamp(0.0, 1.0)) * hu as f32).floor() as usize;
                    let by1 = (((cy + bound).clamp(0.0, 1.0)) * hu as f32).ceil() as usize;
                    let ix0 = bx0.max(x0);
                    let ix1 = bx1.min(x1);
                    let iy0 = by0.max(y0);
                    let iy1 = by1.min(y1);
                    if ix0 >= ix1 || iy0 >= iy1 {
                        continue;
                    }
                    let du = (iw / (sx * wu as f32)).max(0.0);
                    let dv = (ih / (sy * hu as f32)).max(0.0);
                    let use_supersample = du > 1.3 || dv > 1.3;

                    for y in iy0..iy1 {
                        let v = (y as f32 + 0.5) / hu as f32;
                        let dy = v - cy;
                        for x in ix0..ix1 {
                            let u = (x as f32 + 0.5) / wu as f32;
                            let dx = u - cx;
                            let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                            let ly = (dx * sin_r + dy * cos_r) / sy + 0.5;
                            if !(0.0..1.0).contains(&lx) || !(0.0..1.0).contains(&ly) {
                                continue;
                            }
                            let sample = if use_supersample {
                                sample_decal_supersampled(
                                    image,
                                    lx * iw - 0.5,
                                    ly * ih - 0.5,
                                    du,
                                    dv,
                                )
                            } else {
                                sample_bilinear_rgba(image, lx * iw - 0.5, ly * ih - 0.5)
                            };
                            let a = (f32::from(sample[3]) / 255.0) * op;
                            if a <= 0.001 {
                                continue;
                            }
                            let o = (y - y0) * rw + (x - x0);
                            let dst = &mut albedo[o * 4..o * 4 + 4];
                            for k in 0..3 {
                                dst[k] = blend_channel(mode, dst[k], sample[k], a);
                            }
                            if *block_tank_camo {
                                let bg = f32::from(dst[3]);
                                dst[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            if let Some(rv) = *override_roughness {
                                let bg = f32::from(roughness[o]);
                                roughness[o] = (bg + (f32::from(rv) - bg) * a).round() as u8;
                                any_mr_layer = true;
                            }
                            if let Some(mv) = *override_metallic {
                                let bg = f32::from(metallic[o]);
                                metallic[o] = (bg + (f32::from(mv) - bg) * a).round() as u8;
                                any_mr_layer = true;
                            }
                        }
                    }
                }
                SkinLayerKind::ProjectedDecal3D {
                    image,
                    origin,
                    normal,
                    right,
                    up,
                    size_m,
                    depth_m,
                    angle_cutoff_deg,
                    rotation_deg,
                    mirror_x,
                    mirror_axis_z,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } => {
                    let Some(maps) = self.baked_maps.as_ref() else {
                        continue;
                    };
                    let orig = Vec3::from_array(*origin);
                    let nrm = Vec3::from_array(*normal).normalize_or(Vec3::Y);
                    let r_axis = Vec3::from_array(*right).normalize_or(Vec3::X);
                    let u_axis = Vec3::from_array(*up).normalize_or(Vec3::Y);
                    let sx = size_m[0].max(0.001);
                    let sy = size_m[1].max(0.001);
                    let depth = (*depth_m).max(0.02);
                    let min_dot = angle_cutoff_deg.clamp(5.0, 90.0).to_radians().cos();
                    let angle_hi = (min_dot + 0.04).min(1.0);
                    let depth_lo = depth * 0.96;
                    let (sin_r, cos_r) = (-rotation_deg.to_radians()).sin_cos();
                    let iw = image.width as f32;
                    let ih = image.height as f32;
                    let inv_w = 1.0 / wu as f32;
                    let inv_h = 1.0 / hu as f32;
                    let mirror = *mirror_x;
                    let axis_z = *mirror_axis_z;
                    let block = *block_tank_camo;
                    let ov_r = *override_roughness;
                    let ov_m = *override_metallic;
                    let mirror_vec = |v: Vec3| -> Vec3 {
                        if axis_z {
                            Vec3::new(v.x, v.y, -v.z)
                        } else {
                            Vec3::new(-v.x, v.y, v.z)
                        }
                    };
                    let smoothstep = |edge0: f32, edge1: f32, x: f32| -> f32 {
                        if edge1 <= edge0 {
                            return if x >= edge1 { 1.0 } else { 0.0 };
                        }
                        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    };
                    let eval_premul = |p: Vec3, n: Vec3| -> [f32; 4] {
                        let nd = n.dot(nrm);
                        if nd < min_dot {
                            return [0.0; 4];
                        }
                        let rel = p - orig;
                        let dz = rel.dot(nrm).abs();
                        if dz > depth {
                            return [0.0; 4];
                        }
                        let dx = rel.dot(r_axis);
                        let dy = rel.dot(u_axis);
                        let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                        let ly = -(dx * sin_r + dy * cos_r) / sy + 0.5;
                        if !(0.0..1.0).contains(&lx) || !(0.0..1.0).contains(&ly) {
                            return [0.0; 4];
                        }
                        let angle_fade = smoothstep(min_dot, angle_hi, nd);
                        let depth_fade = 1.0 - smoothstep(depth_lo, depth, dz);
                        let fade = angle_fade * depth_fade;
                        if fade <= 1e-4 {
                            return [0.0; 4];
                        }
                        let s = sample_bilinear_rgba(image, lx * iw - 0.5, ly * ih - 0.5);
                        let a = (f32::from(s[3]) / 255.0) * fade;
                        [
                            f32::from(s[0]) * a,
                            f32::from(s[1]) * a,
                            f32::from(s[2]) * a,
                            a,
                        ]
                    };
                    let in_relaxed_frustum = |p: Vec3, n: Vec3| -> bool {
                        let nd = n.dot(nrm);
                        if nd < min_dot - 0.12 {
                            return false;
                        }
                        let rel = p - orig;
                        if rel.dot(nrm).abs() > depth * 1.15 {
                            return false;
                        }
                        let dx = rel.dot(r_axis);
                        let dy = rel.dot(u_axis);
                        let lx = (dx * cos_r - dy * sin_r) / sx + 0.5;
                        let ly = -(dx * sin_r + dy * cos_r) / sy + 0.5;
                        (-0.08..=1.08).contains(&lx) && (-0.08..=1.08).contains(&ly)
                    };
                    let max_r = (sx * 0.55).hypot(sy * 0.55).hypot(depth * 1.15)
                        + maps.seam_threshold * 1.5;
                    let max_r_sq = max_r * max_r;
                    const SUB_OFFSETS: [(f32, f32); 4] =
                        [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)];

                    for dy in 0..rh {
                        let fy = (y0 + dy) as f32 + 0.5;
                        let v = fy * inv_h;
                        for dx in 0..rw {
                            let fx = (x0 + dx) as f32 + 0.5;
                            let u = fx * inv_w;
                            let Some(fast_p) = maps.sample_world_fast(u, v) else {
                                continue;
                            };
                            if (fast_p - orig).length_squared() > max_r_sq {
                                if !mirror {
                                    continue;
                                }
                                let fast_mp = mirror_vec(fast_p);
                                if (fast_mp - orig).length_squared() > max_r_sq {
                                    continue;
                                }
                            }
                            let Some((cwp, cwn)) = maps.sample_world(u, v) else {
                                continue;
                            };
                            if !mirror && !in_relaxed_frustum(cwp, cwn) {
                                continue;
                            }
                            if mirror {
                                let mp = mirror_vec(cwp);
                                let mn = mirror_vec(cwn);
                                if !in_relaxed_frustum(cwp, cwn) && !in_relaxed_frustum(mp, mn) {
                                    continue;
                                }
                            }
                            let mut acc = [0.0f32; 4];
                            for (ox, oy) in SUB_OFFSETS {
                                let Some((wp, wn)) =
                                    maps.sample_world((fx + ox) * inv_w, (fy + oy) * inv_h)
                                else {
                                    continue;
                                };
                                let mut sp = eval_premul(wp, wn);
                                if sp[3] < 1e-4 && mirror {
                                    sp = eval_premul(mirror_vec(wp), mirror_vec(wn));
                                }
                                acc[0] += sp[0];
                                acc[1] += sp[1];
                                acc[2] += sp[2];
                                acc[3] += sp[3];
                            }
                            let a = (acc[3] * 0.25) * op;
                            if a <= 0.001 {
                                continue;
                            }
                            let inv_a = 1.0 / acc[3].max(1e-5);
                            let sample_rgb = [
                                (acc[0] * inv_a).round().clamp(0.0, 255.0) as u8,
                                (acc[1] * inv_a).round().clamp(0.0, 255.0) as u8,
                                (acc[2] * inv_a).round().clamp(0.0, 255.0) as u8,
                            ];
                            let o = dy * rw + dx;
                            let dst_c = &mut albedo[o * 4..o * 4 + 4];
                            for k in 0..3 {
                                dst_c[k] = blend_channel(mode, dst_c[k], sample_rgb[k], a);
                            }
                            if block {
                                let bg = f32::from(dst_c[3]);
                                dst_c[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            if let Some(rv) = ov_r {
                                let bg = f32::from(roughness[o]);
                                roughness[o] = (bg + (f32::from(rv) - bg) * a).round() as u8;
                                any_mr_layer = true;
                            }
                            if let Some(mv) = ov_m {
                                let bg = f32::from(metallic[o]);
                                metallic[o] = (bg + (f32::from(mv) - bg) * a).round() as u8;
                                any_mr_layer = true;
                            }
                        }
                    }
                }
                SkinLayerKind::ProceduralCamo {
                    preset,
                    scale,
                    seed,
                    block_tank_camo,
                    triplanar_3d,
                } => {
                    let scale = (*scale).max(0.5);
                    let seed = *seed;
                    let preset = *preset;
                    let block = *block_tank_camo;
                    let maps_opt = if *triplanar_3d {
                        self.baked_maps.as_ref()
                    } else {
                        None
                    };
                    for dy in 0..rh {
                        let v = (y0 + dy) as f32 / hu as f32;
                        for dx in 0..rw {
                            let u = (x0 + dx) as f32 / wu as f32;
                            let rgb = if let Some(maps) = maps_opt {
                                if let Some((wp, wn)) = maps.sample_world(u, v) {
                                    let an = wn.abs();
                                    let (tx, ty) = if an.y >= an.x && an.y >= an.z {
                                        (wp.x, wp.z)
                                    } else if an.x >= an.z {
                                        (wp.z, wp.y)
                                    } else {
                                        (wp.x, wp.y)
                                    };
                                    eval_camo_preset(
                                        preset,
                                        tx * scale * 0.35,
                                        ty * scale * 0.35,
                                        seed,
                                    )
                                } else {
                                    eval_camo_preset(preset, u * scale, v * scale, seed)
                                }
                            } else {
                                eval_camo_preset(preset, u * scale, v * scale, seed)
                            };
                            let o = dy * rw + dx;
                            let dst = &mut albedo[o * 4..o * 4 + 4];
                            for k in 0..3 {
                                dst[k] = blend_channel(mode, dst[k], rgb[k], op);
                            }
                            if block {
                                let bg = f32::from(dst[3]);
                                dst[3] = (bg * (1.0 - op)).round() as u8;
                            }
                        }
                    }
                }
                SkinLayerKind::SmartWeathering {
                    kind,
                    intensity,
                    threshold,
                    color,
                    block_tank_camo,
                } => {
                    let Some(maps) = self.baked_maps.as_ref() else {
                        continue;
                    };
                    let kind = *kind;
                    let intensity = intensity.clamp(0.0, 2.0);
                    let threshold = threshold.clamp(0.05, 0.95);
                    let col = *color;
                    let block = *block_tank_camo;
                    for dy in 0..rh {
                        let v = ((y0 + dy) as f32 + 0.5) / hu as f32;
                        for dx in 0..rw {
                            let u = ((x0 + dx) as f32 + 0.5) / wu as f32;
                            let (ao, curv, height_n, up_n) = maps.sample_maps(u, v);
                            let breakup = fbm(u * 24.0, v * 24.0, 777);
                            let mask = match kind {
                                WeatheringKind::EdgeMetalChipping => {
                                    let edge = ((curv - threshold) / (1.0 - threshold).max(0.05))
                                        .clamp(0.0, 1.0);
                                    ((edge * (0.45 + breakup * 0.9)) * intensity).clamp(0.0, 1.0)
                                }
                                WeatheringKind::PanelCreviceGrime => {
                                    let occ = (1.0 - ao - (1.0 - threshold) * 0.5)
                                        / (1.0 - (1.0 - threshold) * 0.5).max(0.05);
                                    (occ.clamp(0.0, 1.0) * (0.6 + breakup * 0.6) * intensity)
                                        .clamp(0.0, 1.0)
                                }
                                WeatheringKind::LowerHullMud => {
                                    let low = ((threshold - height_n) / threshold.max(0.05))
                                        .clamp(0.0, 1.0);
                                    let splatter = if breakup > 0.38 { 1.0 } else { breakup * 1.8 };
                                    (low * splatter * intensity).clamp(0.0, 1.0)
                                }
                                WeatheringKind::TopDustSnow => {
                                    let top = ((up_n - threshold * 0.6)
                                        / (1.0 - threshold * 0.6).max(0.05))
                                    .clamp(0.0, 1.0);
                                    (top * (0.5 + breakup * 0.7) * intensity).clamp(0.0, 1.0)
                                }
                            };
                            let a = (mask * op).clamp(0.0, 1.0);
                            if a <= 0.002 {
                                continue;
                            }
                            let o = dy * rw + dx;
                            let dst_c = &mut albedo[o * 4..o * 4 + 4];
                            for k in 0..3 {
                                dst_c[k] = blend_channel(mode, dst_c[k], col[k], a);
                            }
                            if block {
                                let bg = f32::from(dst_c[3]);
                                dst_c[3] = (bg * (1.0 - a)).round() as u8;
                            }
                            match kind {
                                WeatheringKind::EdgeMetalChipping => {
                                    let bg_m = f32::from(metallic[o]);
                                    metallic[o] = (bg_m + (235.0 - bg_m) * a).round() as u8;
                                    let bg_r = f32::from(roughness[o]);
                                    roughness[o] = (bg_r + (75.0 - bg_r) * a).round() as u8;
                                }
                                WeatheringKind::LowerHullMud
                                | WeatheringKind::PanelCreviceGrime
                                | WeatheringKind::TopDustSnow => {
                                    let bg_r = f32::from(roughness[o]);
                                    roughness[o] = (bg_r + (242.0 - bg_r) * a).round() as u8;
                                    let bg_m = f32::from(metallic[o]);
                                    metallic[o] = (bg_m * (1.0 - a)).round() as u8;
                                }
                            }
                            any_mr_layer = true;
                        }
                    }
                }
            }
        }

        // Write updated sub-rect back into flattened GPU buffers
        for dy in 0..rh {
            let sy = y0 + dy;
            let dst_start = sy * wu + x0;
            let src_start = dy * rw;
            self.composited_albedo_rgba[dst_start * 4..(dst_start + rw) * 4]
                .copy_from_slice(&albedo[src_start * 4..(src_start + rw) * 4]);
            if any_mr_layer && self.composited_mr_rgba.len() >= wu * hu * 4 {
                for dx in 0..rw {
                    let s = src_start + dx;
                    let d = (dst_start + dx) * 4;
                    self.composited_mr_rgba[d] = 0;
                    self.composited_mr_rgba[d + 1] = roughness[s];
                    self.composited_mr_rgba[d + 2] = metallic[s];
                    self.composited_mr_rgba[d + 3] = 255;
                }
            }
        }

        self.revision = self.revision.wrapping_add(1);
        if any_mr_layer {
            self.mr_revision = self.mr_revision.wrapping_add(1);
        }
        self.dirty_history.push((self.revision, r));
        if self.dirty_history.len() > 32 {
            self.dirty_history.remove(0);
        }
    }

    fn ensure_active_paint_layer(&mut self) -> usize {
        match self.active_layer {
            Some(i)
                if matches!(
                    self.layers.get(i).map(|l| &l.kind),
                    Some(SkinLayerKind::Paint { .. })
                ) =>
            {
                i
            }
            _ => {
                let name = format!("Paint Layer {}", self.layers.len() + 1);
                self.layers
                    .push(SkinLayer::new_paint(name, self.width, self.height));
                let idx = self.layers.len() - 1;
                self.active_layer = Some(idx);
                idx
            }
        }
    }

    fn stamp_dab_internal(
        &mut self,
        layer_idx: usize,
        uv: Vec2,
        brush: BrushSettings,
        erase: bool,
    ) -> Option<DirtyRect> {
        let u = uv.x.rem_euclid(1.0);
        let v = uv.y.rem_euclid(1.0);
        let w = self.width as usize;
        let h = self.height as usize;

        let SkinLayerKind::Paint {
            color_rgba,
            roughness_ra,
            metallic_ma,
            camo_mask_ca,
        } = &mut self.layers[layer_idx].kind
        else {
            return None;
        };

        let rx = (brush.radius_uv * w as f32).max(0.5);
        let ry = (brush.radius_uv * h as f32).max(0.5);
        let cx = u * w as f32;
        let cy = v * h as f32;
        let x0 = ((cx - rx).floor().max(0.0)) as usize;
        let x1 = ((cx + rx).ceil().min(w as f32)) as usize;
        let y0 = ((cy - ry).floor().max(0.0)) as usize;
        let y1 = ((cy + ry).ceil().min(h as f32)) as usize;

        let hardness = brush.hardness.clamp(0.0, 0.999);
        let mut changed = false;

        for y in y0..y1 {
            let dy = (y as f32 + 0.5 - cy) / ry;
            for x in x0..x1 {
                let dx = (x as f32 + 0.5 - cx) / rx;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > 1.0 {
                    continue;
                }
                let falloff = if dist <= hardness {
                    1.0
                } else {
                    let t = ((dist - hardness) / (1.0 - hardness)).clamp(0.0, 1.0);
                    1.0 - t * t * (3.0 - 2.0 * t)
                };
                let alpha = (falloff * brush.opacity).clamp(0.0, 1.0);
                if alpha <= 0.001 {
                    continue;
                }
                let idx = y * w + x;
                if erase {
                    let keep = 1.0 - alpha;
                    color_rgba[idx * 4 + 3] =
                        (f32::from(color_rgba[idx * 4 + 3]) * keep).round() as u8;
                    roughness_ra[idx * 2 + 1] =
                        (f32::from(roughness_ra[idx * 2 + 1]) * keep).round() as u8;
                    metallic_ma[idx * 2 + 1] =
                        (f32::from(metallic_ma[idx * 2 + 1]) * keep).round() as u8;
                    camo_mask_ca[idx * 2 + 1] =
                        (f32::from(camo_mask_ca[idx * 2 + 1]) * keep).round() as u8;
                } else {
                    if brush.paint_color {
                        let dst = &mut color_rgba[idx * 4..idx * 4 + 4];
                        let prev_a = f32::from(dst[3]) / 255.0;
                        let out_a = alpha + prev_a * (1.0 - alpha);
                        if out_a > 0.0 {
                            for k in 0..3 {
                                let c = (f32::from(brush.color[k]) * alpha
                                    + f32::from(dst[k]) * prev_a * (1.0 - alpha))
                                    / out_a;
                                dst[k] = c.round().clamp(0.0, 255.0) as u8;
                            }
                            dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                    if brush.paint_roughness {
                        let dst = &mut roughness_ra[idx * 2..idx * 2 + 2];
                        dst[0] = brush.roughness;
                        dst[1] = dst[1].max((alpha * 255.0).round() as u8);
                    }
                    if brush.paint_metallic {
                        let dst = &mut metallic_ma[idx * 2..idx * 2 + 2];
                        dst[0] = brush.metallic;
                        dst[1] = dst[1].max((alpha * 255.0).round() as u8);
                    }
                    if brush.paint_camo_mask {
                        let dst = &mut camo_mask_ca[idx * 2..idx * 2 + 2];
                        dst[0] = brush.camo_passthrough;
                        dst[1] = dst[1].max((alpha * 255.0).round() as u8);
                    }
                }
                changed = true;
            }
        }
        changed.then_some(DirtyRect::new(x0 as u32, y0 as u32, x1 as u32, y1 as u32))
    }

    /// Stamp an interpolated line of brush dabs onto `layer_idx` without recompositing yet,
    /// returning the union [`DirtyRect`] touched.
    pub fn stamp_uv_line_raw(
        &mut self,
        layer_idx: usize,
        from: Vec2,
        to: Vec2,
        brush: BrushSettings,
        erase: bool,
    ) -> Option<DirtyRect> {
        let dist = from.distance(to);
        let max_dim = self.width.max(self.height).max(64) as f32;
        let r_px = (brush.radius_uv * max_dim).max(0.5);
        let step_px = (r_px * 0.25).max(0.5);
        let steps = ((dist * max_dim / step_px).ceil() as usize).clamp(1, 4096);
        let mut union: Option<DirtyRect> = None;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let uv = from.lerp(to, t);
            if let Some(d) = self.stamp_dab_internal(layer_idx, uv, brush, erase) {
                union = Some(match union {
                    Some(u) => u.union(d),
                    None => d,
                });
            }
        }
        union
    }

    /// Stamp a crisp hard-edged integer pixel block onto `layer_idx` without recompositing yet.
    ///
    /// - For `size_px <= 2`, stamps an exact `1×1` or `2×2` integer square centered at `(cx, cy)`.
    /// - For `size_px >= 3`, stamps a hard-edged circular pixel disc with zero anti-aliasing bleed.
    pub fn stamp_pixel_block_raw(
        &mut self,
        layer_idx: usize,
        cx: i32,
        cy: i32,
        size_px: u32,
        brush: BrushSettings,
        erase: bool,
    ) -> Option<DirtyRect> {
        let w = self.width as i32;
        let h = self.height as i32;
        if w <= 0 || h <= 0 {
            return None;
        }
        let SkinLayerKind::Paint {
            color_rgba,
            roughness_ra,
            metallic_ma,
            camo_mask_ca,
        } = &mut self.layers.get_mut(layer_idx)?.kind
        else {
            return None;
        };

        let sz = size_px.clamp(1, 512) as i32;
        let (x_min, x_max, y_min, y_max) = if sz == 1 {
            (cx, cx, cy, cy)
        } else if sz == 2 {
            (cx, cx + 1, cy, cy + 1)
        } else {
            let half = sz / 2;
            (
                cx - half,
                cx + (sz - 1 - half),
                cy - half,
                cy + (sz - 1 - half),
            )
        };

        let cx_f = (x_min + x_max) as f32 * 0.5;
        let cy_f = (y_min + y_max) as f32 * 0.5;
        let max_r = sz as f32 * 0.5;
        let max_r_sq = max_r * max_r + 0.01;
        let opacity = brush.opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return None;
        }

        let bx0 = x_min.clamp(0, w - 1);
        let by0 = y_min.clamp(0, h - 1);
        let bx1 = x_max.clamp(0, w - 1);
        let by1 = y_max.clamp(0, h - 1);
        if bx0 > bx1 || by0 > by1 {
            return None;
        }

        let wu = w as usize;
        let mut changed = false;
        for py in by0..=by1 {
            for px in bx0..=bx1 {
                if sz >= 3 {
                    let dx = px as f32 - cx_f;
                    let dy = py as f32 - cy_f;
                    if dx * dx + dy * dy > max_r_sq {
                        continue;
                    }
                }
                let idx = (py as usize) * wu + (px as usize);
                if erase {
                    let keep = 1.0 - opacity;
                    color_rgba[idx * 4 + 3] =
                        (f32::from(color_rgba[idx * 4 + 3]) * keep).round() as u8;
                    roughness_ra[idx * 2 + 1] =
                        (f32::from(roughness_ra[idx * 2 + 1]) * keep).round() as u8;
                    metallic_ma[idx * 2 + 1] =
                        (f32::from(metallic_ma[idx * 2 + 1]) * keep).round() as u8;
                    camo_mask_ca[idx * 2 + 1] =
                        (f32::from(camo_mask_ca[idx * 2 + 1]) * keep).round() as u8;
                } else {
                    if brush.paint_color {
                        let dst = &mut color_rgba[idx * 4..idx * 4 + 4];
                        let prev_a = f32::from(dst[3]) / 255.0;
                        let out_a = (opacity + prev_a * (1.0 - opacity)).clamp(0.0, 1.0);
                        if out_a > 0.001 {
                            for k in 0..3 {
                                let p = f32::from(dst[k]) / 255.0;
                                let s = f32::from(brush.color[k]) / 255.0;
                                let blended = (s * opacity + p * prev_a * (1.0 - opacity)) / out_a;
                                dst[k] = (blended * 255.0).round().clamp(0.0, 255.0) as u8;
                            }
                            dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                    let a_u8 = (opacity * 255.0).round().clamp(0.0, 255.0) as u8;
                    if brush.paint_roughness {
                        let dst = &mut roughness_ra[idx * 2..idx * 2 + 2];
                        dst[0] = brush.roughness;
                        dst[1] = dst[1].max(a_u8);
                    }
                    if brush.paint_metallic {
                        let dst = &mut metallic_ma[idx * 2..idx * 2 + 2];
                        dst[0] = brush.metallic;
                        dst[1] = dst[1].max(a_u8);
                    }
                    if brush.paint_camo_mask {
                        let dst = &mut camo_mask_ca[idx * 2..idx * 2 + 2];
                        dst[0] = brush.camo_passthrough;
                        dst[1] = dst[1].max(a_u8);
                    }
                }
                changed = true;
            }
        }

        changed.then_some(DirtyRect::new(
            bx0 as u32,
            by0 as u32,
            (bx1 + 1) as u32,
            (by1 + 1) as u32,
        ))
    }

    /// Draw a crisp integer Bresenham pixel line from `p0` to `p1` (Paint.NET pixel-by-pixel mode)
    /// and perform a single partial `recomposite_rect`.
    pub fn paint_pixel_line(
        &mut self,
        p0: [i32; 2],
        p1: [i32; 2],
        size_px: u32,
        brush: BrushSettings,
        erase: bool,
    ) -> bool {
        let layer_idx = if erase {
            let Some(i) = self.active_layer.filter(|&i| {
                matches!(
                    self.layers.get(i).map(|l| &l.kind),
                    Some(SkinLayerKind::Paint { .. })
                )
            }) else {
                return false;
            };
            i
        } else {
            self.ensure_active_paint_layer()
        };

        let mut x0 = p0[0];
        let mut y0 = p0[1];
        let x1 = p1[0];
        let y1 = p1[1];
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut union: Option<DirtyRect> = None;

        for _ in 0..16384 {
            if let Some(d) = self.stamp_pixel_block_raw(layer_idx, x0, y0, size_px, brush, erase) {
                union = Some(match union {
                    Some(u) => u.union(d),
                    None => d,
                });
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }

        if let Some(dirty) = union {
            let mr_changed = erase || brush.paint_roughness || brush.paint_metallic;
            self.recomposite_rect(dirty, mr_changed);
            true
        } else {
            false
        }
    }

    /// Paint a single circular PBR dab onto the active paint layer (creating one if needed).
    pub fn paint_uv_dab(&mut self, uv: Vec2, brush: BrushSettings) -> bool {
        let layer_idx = self.ensure_active_paint_layer();
        if let Some(dirty) = self.stamp_dab_internal(layer_idx, uv, brush, false) {
            let mr_changed = brush.paint_roughness || brush.paint_metallic;
            self.recomposite_rect(dirty, mr_changed);
            true
        } else {
            false
        }
    }

    /// Erase paint from the active Paint layer back toward transparent (Paint.NET Eraser tool).
    pub fn erase_uv_dab(&mut self, uv: Vec2, brush: BrushSettings) -> bool {
        let Some(layer_idx) = self.active_layer.filter(|&i| {
            matches!(
                self.layers.get(i).map(|l| &l.kind),
                Some(SkinLayerKind::Paint { .. })
            )
        }) else {
            return false;
        };
        if let Some(dirty) = self.stamp_dab_internal(layer_idx, uv, brush, true) {
            self.recomposite_rect(dirty, true);
            true
        } else {
            false
        }
    }

    /// Draw a smooth interpolated stroke or straight line between two UV points (Paint.NET Line & smooth Brush).
    pub fn paint_uv_line(
        &mut self,
        from: Vec2,
        to: Vec2,
        brush: BrushSettings,
        erase: bool,
    ) -> bool {
        let layer_idx = if erase {
            let Some(i) = self.active_layer.filter(|&i| {
                matches!(
                    self.layers.get(i).map(|l| &l.kind),
                    Some(SkinLayerKind::Paint { .. })
                )
            }) else {
                return false;
            };
            i
        } else {
            self.ensure_active_paint_layer()
        };

        if let Some(dirty) = self.stamp_uv_line_raw(layer_idx, from, to, brush, erase) {
            let mr_changed = erase || brush.paint_roughness || brush.paint_metallic;
            self.recomposite_rect(dirty, mr_changed);
            true
        } else {
            false
        }
    }

    /// Sample the composited RGB color at a UV coordinate (Paint.NET Color Picker / Eyedropper).
    pub fn sample_composited_rgb(&self, uv: Vec2) -> [u8; 3] {
        let w = self.width.max(1) as usize;
        let h = self.height.max(1) as usize;
        let x = ((uv.x.rem_euclid(1.0) * w as f32).floor() as usize).min(w - 1);
        let y = ((uv.y.rem_euclid(1.0) * h as f32).floor() as usize).min(h - 1);
        let o = (y * w + x) * 4;
        if o + 3 <= self.composited_albedo_rgba.len() {
            [
                self.composited_albedo_rgba[o],
                self.composited_albedo_rgba[o + 1],
                self.composited_albedo_rgba[o + 2],
            ]
        } else {
            [128, 128, 128]
        }
    }

    /// Paint.NET-style Paint Bucket contiguous flood fill on the active Paint layer using tolerance (`0..=100%`).
    pub fn flood_fill_uv(&mut self, uv: Vec2, brush: BrushSettings, tolerance_pct: f32) -> bool {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return false;
        }
        let sx = ((uv.x.rem_euclid(1.0) * w as f32).floor() as usize).min(w - 1);
        let sy = ((uv.y.rem_euclid(1.0) * h as f32).floor() as usize).min(h - 1);
        let start_idx = sy * w + sx;
        let src_comp = self.composited_albedo_rgba.clone();
        if src_comp.len() < w * h * 4 {
            return false;
        }
        let target = [
            i32::from(src_comp[start_idx * 4]),
            i32::from(src_comp[start_idx * 4 + 1]),
            i32::from(src_comp[start_idx * 4 + 2]),
        ];
        // Euclidean RGB threshold scaled so 0% = exact match, 100% = full RGB cube diagonal (442)
        let max_dist_sq = ((tolerance_pct.clamp(0.0, 100.0) / 100.0) * 442.0).powi(2);

        let mut visited = vec![false; w * h];
        let mut stack = Vec::with_capacity(4096);
        visited[start_idx] = true;
        stack.push((sx, sy));

        let layer_idx = self.ensure_active_paint_layer();
        let SkinLayerKind::Paint {
            color_rgba,
            roughness_ra,
            metallic_ma,
            camo_mask_ca,
        } = &mut self.layers[layer_idx].kind
        else {
            return false;
        };

        let alpha = brush.opacity.clamp(0.01, 1.0);
        let alpha_u8 = (alpha * 255.0).round() as u8;
        let mut changed = false;

        while let Some((x, y)) = stack.pop() {
            let idx = y * w + x;
            if brush.paint_color {
                let dst = &mut color_rgba[idx * 4..idx * 4 + 4];
                let prev_a = f32::from(dst[3]) / 255.0;
                let out_a = alpha + prev_a * (1.0 - alpha);
                if out_a > 0.0 {
                    for k in 0..3 {
                        let c = (f32::from(brush.color[k]) * alpha
                            + f32::from(dst[k]) * prev_a * (1.0 - alpha))
                            / out_a;
                        dst[k] = c.round().clamp(0.0, 255.0) as u8;
                    }
                    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
            if brush.paint_roughness {
                let dst = &mut roughness_ra[idx * 2..idx * 2 + 2];
                dst[0] = brush.roughness;
                dst[1] = dst[1].max(alpha_u8);
            }
            if brush.paint_metallic {
                let dst = &mut metallic_ma[idx * 2..idx * 2 + 2];
                dst[0] = brush.metallic;
                dst[1] = dst[1].max(alpha_u8);
            }
            if brush.paint_camo_mask {
                let dst = &mut camo_mask_ca[idx * 2..idx * 2 + 2];
                dst[0] = brush.camo_passthrough;
                dst[1] = dst[1].max(alpha_u8);
            }
            changed = true;

            let neighbors = [
                (x.wrapping_sub(1), y, x > 0),
                (x + 1, y, x + 1 < w),
                (x, y.wrapping_sub(1), y > 0),
                (x, y + 1, y + 1 < h),
            ];
            for (nx, ny, ok) in neighbors {
                if !ok {
                    continue;
                }
                let nidx = ny * w + nx;
                if visited[nidx] {
                    continue;
                }
                let dr = i32::from(src_comp[nidx * 4]) - target[0];
                let dg = i32::from(src_comp[nidx * 4 + 1]) - target[1];
                let db = i32::from(src_comp[nidx * 4 + 2]) - target[2];
                if (dr * dr + dg * dg + db * db) as f32 <= max_dist_sq {
                    visited[nidx] = true;
                    stack.push((nx, ny));
                }
            }
        }

        if changed {
            self.recomposite();
        }
        changed
    }

    /// Paint.NET-style Rectangle or Ellipse shape (filled or crisp outline) onto the active Paint layer.
    pub fn draw_uv_shape(
        &mut self,
        start_uv: Vec2,
        end_uv: Vec2,
        shape: ShapeKind,
        filled: bool,
        brush: BrushSettings,
    ) -> bool {
        let w = self.width as usize;
        let h = self.height as usize;
        let u0 = start_uv.x.min(end_uv.x).clamp(0.0, 1.0);
        let u1 = start_uv.x.max(end_uv.x).clamp(0.0, 1.0);
        let v0 = start_uv.y.min(end_uv.y).clamp(0.0, 1.0);
        let v1 = start_uv.y.max(end_uv.y).clamp(0.0, 1.0);
        if (u1 - u0) < 0.0005 || (v1 - v0) < 0.0005 {
            return false;
        }

        let layer_idx = self.ensure_active_paint_layer();
        let SkinLayerKind::Paint {
            color_rgba,
            roughness_ra,
            metallic_ma,
            camo_mask_ca,
        } = &mut self.layers[layer_idx].kind
        else {
            return false;
        };

        let stroke_uv = (brush.radius_uv * 0.6).max(1.5 / w.max(h) as f32);
        let x0 = ((u0 - stroke_uv).max(0.0) * w as f32).floor() as usize;
        let x1 = ((u1 + stroke_uv).min(1.0) * w as f32).ceil() as usize;
        let y0 = ((v0 - stroke_uv).max(0.0) * h as f32).floor() as usize;
        let y1 = ((v1 + stroke_uv).min(1.0) * h as f32).ceil() as usize;

        let cx = (u0 + u1) * 0.5;
        let cy = (v0 + v1) * 0.5;
        let rx = ((u1 - u0) * 0.5).max(0.0005);
        let ry = ((v1 - v0) * 0.5).max(0.0005);
        let alpha = brush.opacity.clamp(0.01, 1.0);
        let alpha_u8 = (alpha * 255.0).round() as u8;
        let mut changed = false;

        for y in y0..y1.min(h) {
            let v = (y as f32 + 0.5) / h as f32;
            for x in x0..x1.min(w) {
                let u = (x as f32 + 0.5) / w as f32;
                let inside = match shape {
                    ShapeKind::Rectangle => {
                        let in_outer = u >= u0 && u <= u1 && v >= v0 && v <= v1;
                        if filled {
                            in_outer
                        } else {
                            let in_inner = u >= u0 + stroke_uv
                                && u <= u1 - stroke_uv
                                && v >= v0 + stroke_uv
                                && v <= v1 - stroke_uv;
                            in_outer && !in_inner
                        }
                    }
                    ShapeKind::Ellipse => {
                        let nx = (u - cx) / rx;
                        let ny = (v - cy) / ry;
                        let r = (nx * nx + ny * ny).sqrt();
                        if filled {
                            r <= 1.0
                        } else {
                            let inner_rx = (rx - stroke_uv).max(0.0001);
                            let inner_ry = (ry - stroke_uv).max(0.0001);
                            let inx = (u - cx) / inner_rx;
                            let iny = (v - cy) / inner_ry;
                            r <= 1.0 && (inx * inx + iny * iny).sqrt() >= 1.0
                        }
                    }
                };
                if !inside {
                    continue;
                }
                let idx = y * w + x;
                if brush.paint_color {
                    let dst = &mut color_rgba[idx * 4..idx * 4 + 4];
                    let prev_a = f32::from(dst[3]) / 255.0;
                    let out_a = alpha + prev_a * (1.0 - alpha);
                    if out_a > 0.0 {
                        for k in 0..3 {
                            let c = (f32::from(brush.color[k]) * alpha
                                + f32::from(dst[k]) * prev_a * (1.0 - alpha))
                                / out_a;
                            dst[k] = c.round().clamp(0.0, 255.0) as u8;
                        }
                        dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
                if brush.paint_roughness {
                    let dst = &mut roughness_ra[idx * 2..idx * 2 + 2];
                    dst[0] = brush.roughness;
                    dst[1] = dst[1].max(alpha_u8);
                }
                if brush.paint_metallic {
                    let dst = &mut metallic_ma[idx * 2..idx * 2 + 2];
                    dst[0] = brush.metallic;
                    dst[1] = dst[1].max(alpha_u8);
                }
                if brush.paint_camo_mask {
                    let dst = &mut camo_mask_ca[idx * 2..idx * 2 + 2];
                    dst[0] = brush.camo_passthrough;
                    dst[1] = dst[1].max(alpha_u8);
                }
                changed = true;
            }
        }

        if changed {
            self.recomposite();
        }
        changed
    }

    /// Build a Dagor `_c` RGBA8 texture from the composited stack.
    pub fn export_color_texture(&self) -> Result<RgbaTexture> {
        Ok(RgbaTexture::new(
            self.width,
            self.height,
            self.composited_albedo_rgba.clone(),
        )?)
    }

    /// Build a Dagor `_n` RGBA8 texture from the composited stack (R=smoothness, G=DX normal Y, B=metallic, A=normal X).
    pub fn export_dagor_normal_texture(&self) -> Result<RgbaTexture> {
        let px = (self.width as usize) * (self.height as usize);
        let mut roughness = Vec::with_capacity(px);
        let mut metallic = Vec::with_capacity(px);
        let mut normal_rgb = Vec::with_capacity(px * 3);
        for c in self.composited_mr_rgba.chunks_exact(4) {
            roughness.push(c[1]);
            metallic.push(c[2]);
        }
        for c in self.composited_normal_gl_rgba.chunks_exact(4) {
            normal_rgb.extend_from_slice(&[c[0], c[1], c[2]]);
        }
        let nrm = if self.preserve_factory_normals {
            blend_rnm_normals(&self.base_normal_gl_rgb, &normal_rgb, 0.0)
        } else {
            normal_rgb
        };
        Ok(pack_dagor_normal(
            self.width,
            self.height,
            &roughness,
            &metallic,
            &nrm,
        )?)
    }

    /// Returns `true` if this slot has a factory/imported `*_c_dmg` or `*_n_dmg` mask.
    pub fn has_factory_damage(&self) -> bool {
        self.factory_damage_color.is_some() || self.factory_damage_normal.is_some()
    }

    /// Ensure `self.damage_preview` matches the current composited revision and `damage_settings`.
    pub fn ensure_damage_preview(&mut self) -> &DamageMaps {
        let hash = self.damage_settings.fingerprint();
        let needs_regen = !matches!(
            &self.damage_preview,
            Some(prev) if prev.source_revision == self.revision && prev.settings_hash == hash
        );
        if needs_regen {
            let maps = damage::generate_damage_maps(self, self.damage_settings);
            self.damage_preview = Some(maps);
            self.damage_revision = self.damage_revision.wrapping_add(1);
        }
        self.damage_preview
            .as_ref()
            .expect("damage_preview populated")
    }

    /// Derive the export filename for this slot's damaged albedo (`*_c_dmg.<ext>`).
    pub fn derived_damage_color_filename(&self, ext: &str) -> Option<String> {
        if let Some(ref f) = self.damage_color_filename {
            return Some(swap_extension(f, ext));
        }
        let c_name = self.color_filename.as_deref()?;
        let stem = Path::new(c_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(c_name);
        if stem.to_ascii_lowercase().ends_with("_dmg") {
            return Some(format!("{stem}.{ext}"));
        }
        Some(format!("{stem}_dmg.{ext}"))
    }

    /// Derive the export filename for this slot's damaged packed normal (`*_n_dmg.<ext>`).
    pub fn derived_damage_normal_filename(&self, ext: &str) -> Option<String> {
        if let Some(ref f) = self.damage_normal_filename {
            return Some(swap_extension(f, ext));
        }
        let n_name = self.normal_filename.as_deref()?;
        let stem = Path::new(n_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(n_name);
        if stem.to_ascii_lowercase().ends_with("_dmg") {
            return Some(format!("{stem}.{ext}"));
        }
        Some(format!("{stem}_dmg.{ext}"))
    }

    /// Build a Dagor `*_c_dmg` RGBA8 texture from the current layer stack and `damage_settings`.
    pub fn export_damage_color_texture(&self) -> Result<RgbaTexture> {
        let hash = self.damage_settings.fingerprint();
        let owned;
        let maps = match &self.damage_preview {
            Some(prev) if prev.source_revision == self.revision && prev.settings_hash == hash => {
                prev
            }
            _ => {
                owned = damage::generate_damage_maps(self, self.damage_settings);
                &owned
            }
        };
        Ok(RgbaTexture::new(
            self.width,
            self.height,
            maps.albedo_rgba.clone(),
        )?)
    }

    /// Build a Dagor `*_n_dmg` RGBA8 texture from the current layer stack and `damage_settings`.
    pub fn export_damage_dagor_normal_texture(&self) -> Result<RgbaTexture> {
        let hash = self.damage_settings.fingerprint();
        let owned;
        let maps = match &self.damage_preview {
            Some(prev) if prev.source_revision == self.revision && prev.settings_hash == hash => {
                prev
            }
            _ => {
                owned = damage::generate_damage_maps(self, self.damage_settings);
                &owned
            }
        };
        let px = (self.width as usize) * (self.height as usize);
        let mut roughness = Vec::with_capacity(px);
        let mut metallic = Vec::with_capacity(px);
        let mut normal_rgb = Vec::with_capacity(px * 3);
        for c in maps.mr_rgba.chunks_exact(4) {
            roughness.push(c[1]);
            metallic.push(c[2]);
        }
        for c in maps.normal_gl_rgba.chunks_exact(4) {
            normal_rgb.extend_from_slice(&[c[0], c[1], c[2]]);
        }
        Ok(pack_dagor_normal(
            self.width,
            self.height,
            &roughness,
            &metallic,
            &normal_rgb,
        )?)
    }

    /// Apply an externally edited RGBA texture to a named Paint layer (creating it if absent).
    /// Resizes via Lanczos3 when dimensions differ from this slot.
    pub fn apply_external_rgba(&mut self, layer_name: &str, tex: &RgbaTexture) -> usize {
        let rgba_bytes = if tex.width == self.width && tex.height == self.height {
            tex.data.clone()
        } else if let Some(img) = RgbaImage::from_raw(tex.width, tex.height, tex.data.clone()) {
            image::imageops::resize(
                &img,
                self.width,
                self.height,
                image::imageops::FilterType::Lanczos3,
            )
            .into_raw()
        } else {
            tex.data.clone()
        };

        let target_idx = self
            .layers
            .iter()
            .position(|l| l.name == layer_name && matches!(l.kind, SkinLayerKind::Paint { .. }));
        let idx = match target_idx {
            Some(i) => i,
            None => {
                self.layers
                    .push(SkinLayer::new_paint(layer_name, self.width, self.height));
                self.layers.len() - 1
            }
        };

        if let Some(layer) = self.layers.get_mut(idx) {
            layer.visible = true;
            if let SkinLayerKind::Paint {
                color_rgba,
                camo_mask_ca,
                ..
            } = &mut layer.kind
            {
                let expected = (self.width as usize) * (self.height as usize) * 4;
                if rgba_bytes.len() == expected {
                    color_rgba.copy_from_slice(&rgba_bytes);
                    for (px_i, chunk) in color_rgba.chunks_exact(4).enumerate() {
                        let a = chunk[3];
                        camo_mask_ca[px_i * 2] = 0;
                        camo_mask_ca[px_i * 2 + 1] = a;
                    }
                }
            }
        }

        self.active_layer = Some(idx);
        self.recomposite();
        idx
    }

    /// Replace the image of an existing `Decal` or `ProjectedDecal3D` layer, preserving height
    /// and updating width to match the new image aspect ratio.
    pub fn replace_decal_image(&mut self, layer_idx: usize, tex: RgbaTexture) -> bool {
        let aspect = (tex.width as f32 / tex.height.max(1) as f32).clamp(0.05, 20.0);
        let Some(layer) = self.layers.get_mut(layer_idx) else {
            return false;
        };
        let replaced = match &mut layer.kind {
            SkinLayerKind::Decal {
                image, scale_uv, ..
            } => {
                *image = Arc::new(tex);
                scale_uv[0] = (scale_uv[1] * aspect).clamp(0.001, 4.0);
                true
            }
            SkinLayerKind::ProjectedDecal3D { image, size_m, .. } => {
                *image = Arc::new(tex);
                size_m[0] = (size_m[1] * aspect).clamp(0.002, 40.0);
                true
            }
            _ => false,
        };
        if replaced {
            self.recomposite();
        }
        replaced
    }
}

/// One `.blk` variant target to write on export (supports multi-variant folders like JAS39A/C/Hungary/SA/Thailand).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VariantTarget {
    pub variant_id: String,
    pub skin_name: String,
    pub mappings: Vec<TextureMapping>,
}

const MAX_UNDO_HISTORY: usize = 20;

#[derive(Debug, Clone)]
struct UndoEntry {
    slots: Vec<(usize, Vec<SkinLayer>, Option<usize>)>,
}

/// Complete War Thunder Skin Studio project.
pub struct SkinProject {
    pub title: String,
    pub source_dir: Option<PathBuf>,
    pub vehicle_kind: SkinVehicleKind,
    pub vehicle_pack: Option<VehiclePack>,
    /// Display name of the attached 3D vehicle mesh (from `.wtveh`, `.glb`, `.gltf`, or `.obj`).
    pub mesh_label: Option<String>,
    pub mesh: Mesh,
    pub bvh: Bvh,
    /// Maps each `mesh.materials[i]` index to an index in `self.slots`.
    pub material_to_slot: Vec<Option<usize>>,
    pub slots: Vec<TextureSlot>,
    pub active_slot: usize,
    /// Optional index into `self.slots` for the tileable tank camo swatch (e.g. `ger_camo_bronzegruen`).
    pub camo_swatch_slot: Option<usize>,
    pub variants: Vec<VariantTarget>,
    pub camo_preview: TankCamoPreviewParams,
    /// When `true`, 3D & 2D viewports display auto-generated battle-damage (`_c_dmg` / `_n_dmg`) textures.
    pub preview_damaged: bool,
    /// Monotonically incremented whenever the 3D mesh changes (triggers GPU mesh buffer rebuild).
    pub mesh_revision: u64,
    next_decal_group_id: u64,
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
}

impl SkinProject {
    /// Create a starter preview project using `texturecraft_geom::primitives::material_ball()`.
    pub fn empty_preview() -> Self {
        let mut mesh = primitives::material_ball();
        mesh.compute_tangents();
        let bvh = Bvh::new(&mesh);
        let slot = TextureSlot::from_base_textures(
            "preview".into(),
            "Preview Surface".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            None,
            None,
            Some("custom_c.dds".into()),
            Some("custom_n.dds".into()),
        );
        let mat_count = mesh.materials.len().max(1);
        Self {
            title: "Untitled War Thunder Skin".into(),
            source_dir: None,
            vehicle_kind: SkinVehicleKind::Aircraft,
            vehicle_pack: None,
            mesh_label: None,
            mesh,
            bvh,
            material_to_slot: vec![Some(0); mat_count],
            slots: vec![slot],
            active_slot: 0,
            camo_swatch_slot: None,
            variants: Vec::new(),
            camo_preview: TankCamoPreviewParams {
                enabled: false,
                ..Default::default()
            },
            preview_damaged: false,
            mesh_revision: 1,
            next_decal_group_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Open a War Thunder WT Live / `UserSkins` folder (works immediately even without a `.wtveh` 3D model!).
    pub fn open_skin_folder(dir: &Path) -> Result<Self> {
        let folder = SkinFolder::open(dir)?;
        let title = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("War Thunder Skin")
            .to_string();

        // Collect unique slots from the primary variant (merging `_c` + `_n` pairs for the same part)
        let primary = folder
            .variants
            .first()
            .ok_or_else(|| anyhow!("No `.blk` files found in {}", dir.display()))?;

        struct SlotGroup {
            part: VehiclePart,
            role: TextureRole,
            c_file: Option<String>,
            n_file: Option<String>,
            c_dmg_file: Option<String>,
            n_dmg_file: Option<String>,
        }
        let mut part_groups: BTreeMap<(String, bool), SlotGroup> = BTreeMap::new();
        for m in &primary.mappings {
            match m.role {
                TextureRole::AlbedoColor => {
                    let key = (mapping_pair_stem(&m.from), false);
                    let entry = part_groups.entry(key).or_insert_with(|| SlotGroup {
                        part: m.part.clone(),
                        role: TextureRole::AlbedoColor,
                        c_file: None,
                        n_file: None,
                        c_dmg_file: None,
                        n_dmg_file: None,
                    });
                    entry.c_file = Some(m.to.clone());
                }
                TextureRole::PackedNormal => {
                    let key = (mapping_pair_stem(&m.from), false);
                    let entry = part_groups.entry(key).or_insert_with(|| SlotGroup {
                        part: m.part.clone(),
                        role: TextureRole::AlbedoColor,
                        c_file: None,
                        n_file: None,
                        c_dmg_file: None,
                        n_dmg_file: None,
                    });
                    entry.n_file = Some(m.to.clone());
                }
                TextureRole::DamageAlbedo => {
                    let key = (mapping_pair_stem(&m.from), false);
                    let entry = part_groups.entry(key).or_insert_with(|| SlotGroup {
                        part: m.part.clone(),
                        role: TextureRole::AlbedoColor,
                        c_file: None,
                        n_file: None,
                        c_dmg_file: None,
                        n_dmg_file: None,
                    });
                    entry.c_dmg_file = Some(m.to.clone());
                }
                TextureRole::DamageNormal => {
                    let key = (mapping_pair_stem(&m.from), false);
                    let entry = part_groups.entry(key).or_insert_with(|| SlotGroup {
                        part: m.part.clone(),
                        role: TextureRole::AlbedoColor,
                        c_file: None,
                        n_file: None,
                        c_dmg_file: None,
                        n_dmg_file: None,
                    });
                    entry.n_dmg_file = Some(m.to.clone());
                }
                other => {
                    let key = (format!("{:?}:{}", other, m.to), true);
                    part_groups.insert(
                        key,
                        SlotGroup {
                            part: m.part.clone(),
                            role: other,
                            c_file: Some(m.to.clone()),
                            n_file: None,
                            c_dmg_file: None,
                            n_dmg_file: None,
                        },
                    );
                }
            }
        }

        let mut slots = Vec::new();
        let mut camo_swatch_slot = None;
        for ((key, _), grp) in part_groups {
            let SlotGroup {
                part,
                role,
                c_file,
                n_file,
                c_dmg_file,
                n_dmg_file,
            } = grp;
            let c_tex = c_file
                .as_deref()
                .map(|f| dir.join(f))
                .filter(|p| p.exists())
                .map(|p| read_texture(&p))
                .transpose()?;
            let n_tex = n_file
                .as_deref()
                .map(|f| dir.join(f))
                .filter(|p| p.exists())
                .map(|p| read_texture(&p))
                .transpose()?;
            let c_dmg_tex = c_dmg_file
                .as_deref()
                .map(|f| dir.join(f))
                .filter(|p| p.exists())
                .map(|p| read_texture(&p))
                .transpose()?;
            let n_dmg_tex = n_dmg_file
                .as_deref()
                .map(|f| dir.join(f))
                .filter(|p| p.exists())
                .map(|p| read_texture(&p))
                .transpose()?;

            let label = match (&part, role) {
                (VehiclePart::Body, _) => "Tank Hull / Body".into(),
                (VehiclePart::Turret, _) => "Tank Turret".into(),
                (VehiclePart::Gun, _) => "Tank Gun / Mantlet".into(),
                (VehiclePart::Tracks, _) => "Tank Tracks".into(),
                (VehiclePart::Airframe, _) => "Airframe (_c + _n)".into(),
                (VehiclePart::Cockpit, _) => "Cockpit / Interior".into(),
                (VehiclePart::Auxiliary(name), _) if name == "glass" => "Glass / Canopy".into(),
                (VehiclePart::Auxiliary(name), _) if name == "addarmor" => {
                    format!("Add-On Armor ({key})")
                }
                (_, TextureRole::CamoSwatch) => "Tank Camo Swatch".into(),
                (_, TextureRole::JetFlame) => "Afterburner Flame".into(),
                (_, TextureRole::NormalDetail) => "Micro Normal Detail".into(),
                _ => key.clone(),
            };

            if role == TextureRole::CamoSwatch {
                camo_swatch_slot = Some(slots.len());
            }

            let mut slot = TextureSlot::from_base_textures(
                key,
                label,
                part,
                role,
                c_tex.as_ref(),
                n_tex.as_ref(),
                c_file,
                n_file,
            );
            slot.damage_color_filename = c_dmg_file;
            slot.damage_normal_filename = n_dmg_file;
            if let Some(t) = c_dmg_tex {
                slot.factory_damage_color = Some(Arc::new(t));
                slot.damage_settings.enabled = true;
            }
            if let Some(t) = n_dmg_tex {
                slot.factory_damage_normal = Some(Arc::new(t));
                slot.damage_settings.enabled = true;
            }
            if slot.damage_color_filename.is_some() || slot.damage_normal_filename.is_some() {
                slot.damage_settings.enabled = true;
            }
            slots.push(slot);
        }

        if slots.is_empty() {
            return Ok(Self::empty_preview());
        }

        // Default to the largest primary exterior painted surface (not cockpit, glass, or camo swatch)
        let active_slot = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.role == TextureRole::AlbedoColor
                    && matches!(
                        s.part,
                        VehiclePart::Airframe | VehiclePart::Body | VehiclePart::Turret
                    )
            })
            .max_by_key(|(_, s)| u64::from(s.width) * u64::from(s.height))
            .map(|(i, _)| i)
            .or_else(|| {
                slots
                    .iter()
                    .position(|s| s.role == TextureRole::AlbedoColor)
            })
            .unwrap_or(0);

        let mut mesh = primitives::preview_orb();
        mesh.compute_tangents();
        let bvh = Bvh::new(&mesh);
        let mat_count = mesh.materials.len().max(1);

        let variants = folder
            .variants
            .into_iter()
            .map(|v| VariantTarget {
                variant_id: v.variant_id,
                skin_name: v.skin_name.unwrap_or_else(|| "user".into()),
                mappings: v.mappings,
            })
            .collect();

        let is_tank = folder.vehicle_kind == SkinVehicleKind::Tank;
        Ok(Self {
            title,
            source_dir: Some(dir.to_path_buf()),
            vehicle_kind: folder.vehicle_kind,
            vehicle_pack: None,
            mesh_label: None,
            mesh,
            bvh,
            material_to_slot: vec![Some(active_slot); mat_count],
            slots,
            active_slot,
            camo_swatch_slot,
            variants,
            camo_preview: TankCamoPreviewParams {
                enabled: is_tank,
                ..Default::default()
            },
            preview_damaged: false,
            mesh_revision: 1,
            next_decal_group_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        })
    }

    /// Attach a portable `.wtveh` 3D vehicle pack (extracted via `rivetline-cli pack-vehicle`),
    /// replacing the preview orb with the real multi-part War Thunder tank or aircraft mesh
    /// and auto-binding `.blk` slots to the vehicle's materials!
    pub fn attach_vehicle_pack(&mut self, wtveh_path: &Path) -> Result<()> {
        let pack = VehiclePack::load(wtveh_path)?;
        self.attach_loaded_vehicle_pack(pack)
    }

    /// Attach an already-loaded [`VehiclePack`], clearing any prior stock accessory slots,
    /// hiding FX/null/glass materials, binding custom `.blk` skin slots precisely, and
    /// displaying stock textures for unmodified vehicle parts (pylons, pods, tracks, MG34).
    pub fn attach_loaded_vehicle_pack(&mut self, pack: VehiclePack) -> Result<()> {
        let tc_mesh = pack.to_texturecraft_mesh()?;
        let bvh = Bvh::new(&tc_mesh);

        // Remove any previously appended stock accessory slots from an earlier vehicle attach
        self.slots.retain(|s| !s.is_stock_accessory);
        if self.active_slot >= self.slots.len() {
            self.active_slot = 0;
        }

        if pack.manifest.vehicle_kind != SkinVehicleKind::Unknown {
            self.vehicle_kind = pack.manifest.vehicle_kind;
            self.camo_preview.enabled = self.vehicle_kind == SkinVehicleKind::Tank;
        }

        // If project has no skin loaded yet, populate deduplicated slots from the vehicle's stock textures
        // and auto-generate a primary `.blk` variant targeting its main exterior material(s).
        if self.source_dir.is_none() && self.variants.is_empty() {
            self.slots.clear();
            self.title = pack.manifest.model_name.clone();

            let model_lower = pack.manifest.model_name.to_ascii_lowercase();
            let mut mat_to_slot = vec![None; pack.manifest.materials.len()];
            let mut stock_dedup: HashMap<(Option<String>, Option<String>), usize> = HashMap::new();
            let mut first_textured_slot: Option<usize> = None;
            let mut has_primary = false;
            let mut variant_mappings: Vec<TextureMapping> = Vec::new();
            let mut seen_from: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();

            for mat in &pack.manifest.materials {
                if is_hidden_fx_material(mat) {
                    continue;
                }
                let color_base = mat.color_key.as_deref().map(|k| {
                    k.split("__")
                        .next()
                        .unwrap_or(k)
                        .split('+')
                        .next()
                        .unwrap_or(k)
                        .to_string()
                });
                let dedup_key = (
                    color_base.as_deref().map(str::to_ascii_lowercase),
                    mat.pbr_key.as_deref().map(str::to_ascii_lowercase),
                );
                if let Some(&existing_idx) = stock_dedup.get(&dedup_key) {
                    mat_to_slot[mat.index] = Some(existing_idx);
                    continue;
                }

                let raw_c = mat
                    .raw_color_png
                    .as_deref()
                    .or(mat.color_png.as_deref())
                    .and_then(|k| pack.textures.get(k));
                let raw_n = mat
                    .raw_normal_png
                    .as_deref()
                    .and_then(|k| pack.textures.get(k));
                if raw_c.is_none() && raw_n.is_none() {
                    continue;
                }

                let key_is_accessory = |k: &str| {
                    let lk = k.to_ascii_lowercase();
                    [
                        "_pylon",
                        "_flare",
                        "_adapter",
                        "_seat",
                        "_cockpit",
                        "_inside",
                        "_interior",
                        "_gear",
                        "_wheel",
                        "_glass",
                        "rifled_barrel",
                        "mg_",
                        "track",
                    ]
                    .iter()
                    .any(|tok| lk.contains(tok))
                };
                let is_acc = color_base.as_deref().is_some_and(key_is_accessory)
                    || mat.pbr_key.as_deref().is_some_and(key_is_accessory);
                let is_primary = !is_acc
                    && if self.vehicle_kind == SkinVehicleKind::Tank {
                        matches!(
                            mat.part,
                            VehiclePart::Body | VehiclePart::Turret | VehiclePart::Gun
                        )
                    } else {
                        mat.part == VehiclePart::Airframe
                            && (color_base
                                .as_deref()
                                .is_some_and(|k| k.to_ascii_lowercase().starts_with(&model_lower))
                                || mat.pbr_key.as_deref().is_some_and(|k| {
                                    k.to_ascii_lowercase().starts_with(&model_lower)
                                }))
                    };

                let c_name = if is_primary {
                    color_base.as_ref().map(|k| format!("{k}.dds"))
                } else {
                    None
                };
                let n_name = if is_primary {
                    mat.pbr_key.as_ref().map(|k| format!("{k}.dds"))
                } else {
                    None
                };

                let label = if is_primary {
                    match &mat.part {
                        VehiclePart::Body => "Tank Hull / Body".into(),
                        VehiclePart::Turret => "Tank Turret".into(),
                        VehiclePart::Gun => "Tank Gun / Mantlet".into(),
                        VehiclePart::Airframe => "Airframe (_c + _n)".into(),
                        _ => format!("{} ({:?})", mat.name, mat.part),
                    }
                } else {
                    format!("Stock: {}", mat.name)
                };

                let slot_idx = self.slots.len();
                let mut slot = TextureSlot::from_base_textures(
                    format!("mat_{}", mat.index),
                    label,
                    mat.part.clone(),
                    TextureRole::AlbedoColor,
                    raw_c,
                    raw_n,
                    c_name.clone(),
                    n_name.clone(),
                );
                slot.is_stock_accessory = !is_primary;
                self.slots.push(slot);
                stock_dedup.insert(dedup_key, slot_idx);
                mat_to_slot[mat.index] = Some(slot_idx);
                if first_textured_slot.is_none() {
                    first_textured_slot = Some(slot_idx);
                }

                if is_primary {
                    has_primary = true;
                    if let (Some(base), Some(to_file)) = (color_base, c_name) {
                        let from = format!("{base}*");
                        if seen_from.insert(from.to_ascii_lowercase()) {
                            let (kind, param) = if self.vehicle_kind == SkinVehicleKind::Tank {
                                (MappingKind::SetTex, Some("camo_skin_tex".into()))
                            } else {
                                (MappingKind::ReplaceTex, None)
                            };
                            variant_mappings.push(TextureMapping::new(kind, from, to_file, param));
                        }
                    }
                    if let (Some(pbr_key), Some(to_file)) = (&mat.pbr_key, n_name) {
                        let from = format!("{pbr_key}*");
                        if seen_from.insert(from.to_ascii_lowercase()) {
                            variant_mappings.push(TextureMapping::new(
                                MappingKind::ReplaceTex,
                                from,
                                to_file,
                                None,
                            ));
                        }
                    }
                }
            }

            // Fallback: if no material matched primary heuristics, expose the first textured slot
            if !has_primary
                && let Some(idx) = first_textured_slot
                && let Some(slot) = self.slots.get_mut(idx)
            {
                slot.is_stock_accessory = false;
                if let Some(mat) = pack
                    .manifest
                    .materials
                    .iter()
                    .find(|m| mat_to_slot[m.index] == Some(idx))
                {
                    let base = mat.color_key.as_deref().map(|k| {
                        k.split("__")
                            .next()
                            .unwrap_or(k)
                            .split('+')
                            .next()
                            .unwrap_or(k)
                            .to_string()
                    });
                    slot.color_filename = base.as_ref().map(|k| format!("{k}.dds"));
                    slot.normal_filename = mat.pbr_key.as_ref().map(|k| format!("{k}.dds"));
                    if let (Some(b), Some(to_file)) = (base, slot.color_filename.clone()) {
                        variant_mappings.push(TextureMapping::new(
                            MappingKind::ReplaceTex,
                            format!("{b}*"),
                            to_file,
                            None,
                        ));
                    }
                    if let (Some(p), Some(to_file)) = (&mat.pbr_key, slot.normal_filename.clone()) {
                        variant_mappings.push(TextureMapping::new(
                            MappingKind::ReplaceTex,
                            format!("{p}*"),
                            to_file,
                            None,
                        ));
                    }
                }
            }

            if !variant_mappings.is_empty() {
                self.variants.push(VariantTarget {
                    variant_id: pack.manifest.model_name.clone(),
                    skin_name: "user".into(),
                    mappings: variant_mappings,
                });
            }

            self.material_to_slot = mat_to_slot;
            self.active_slot = self
                .slots
                .iter()
                .position(|s| !s.is_stock_accessory)
                .unwrap_or(0);
        } else {
            // Auto-bind existing skin slots accurately using `.blk` mappings first, then
            // primary part fallback, and stock accessory textures for unmodified parts.
            let model_lower = pack.manifest.model_name.to_ascii_lowercase();
            let preferred_variant = self
                .variants
                .iter()
                .position(|v| v.variant_id.eq_ignore_ascii_case(&pack.manifest.model_name));
            let user_slot_count = self.slots.len();

            let find_variant_slot = |slots: &[TextureSlot],
                                     color_base: Option<&str>,
                                     pbr_base: Option<&str>|
             -> Option<usize> {
                let mut order = Vec::with_capacity(self.variants.len());
                if let Some(idx) = preferred_variant {
                    order.push(idx);
                }
                for i in 0..self.variants.len() {
                    if Some(i) != preferred_variant {
                        order.push(i);
                    }
                }
                for vi in order {
                    let v = &self.variants[vi];
                    for m in &v.mappings {
                        let stem = m.from_stem().to_ascii_lowercase();
                        let matched_mapping = (m.role == TextureRole::AlbedoColor
                            && color_base.is_some_and(|b| b.starts_with(&stem)))
                            || (m.role == TextureRole::PackedNormal
                                && pbr_base.is_some_and(|b| b.starts_with(&stem)));
                        if !matched_mapping {
                            continue;
                        }
                        if let Some(slot_idx) = slots.iter().position(|s| {
                            !s.is_stock_accessory
                                && (s
                                    .color_filename
                                    .as_deref()
                                    .is_some_and(|f| f.eq_ignore_ascii_case(&m.to))
                                    || s.normal_filename
                                        .as_deref()
                                        .is_some_and(|f| f.eq_ignore_ascii_case(&m.to)))
                        }) {
                            return Some(slot_idx);
                        }
                    }
                }
                None
            };

            let mut mat_to_slot = vec![None; pack.manifest.materials.len()];
            let mut stock_cache: HashMap<(Option<String>, Option<String>), usize> = HashMap::new();

            for mat in &pack.manifest.materials {
                if is_hidden_fx_material(mat) {
                    continue;
                }
                let color_base = mat.color_key.as_deref().map(|k| {
                    k.split("__")
                        .next()
                        .unwrap_or(k)
                        .split('+')
                        .next()
                        .unwrap_or(k)
                        .to_ascii_lowercase()
                });
                let pbr_base = mat.pbr_key.as_deref().map(str::to_ascii_lowercase);

                let matched = find_variant_slot(
                    &self.slots[..user_slot_count],
                    color_base.as_deref(),
                    pbr_base.as_deref(),
                )
                .or_else(|| {
                    if matches!(
                        mat.part,
                        VehiclePart::Body | VehiclePart::Turret | VehiclePart::Gun
                    ) {
                        self.slots[..user_slot_count].iter().position(|s| {
                            !s.is_stock_accessory
                                && s.role == TextureRole::AlbedoColor
                                && s.part == mat.part
                        })
                    } else if mat.part == VehiclePart::Airframe
                        && (color_base
                            .as_deref()
                            .is_some_and(|b| b.starts_with(&model_lower))
                            || pbr_base
                                .as_deref()
                                .is_some_and(|b| b.starts_with(&model_lower)))
                    {
                        self.slots[..user_slot_count]
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| {
                                !s.is_stock_accessory
                                    && s.role == TextureRole::AlbedoColor
                                    && s.part == VehiclePart::Airframe
                            })
                            .max_by_key(|(_, s)| u64::from(s.width) * u64::from(s.height))
                            .map(|(i, _)| i)
                    } else {
                        None
                    }
                });

                if let Some(slot_idx) = matched {
                    mat_to_slot[mat.index] = Some(slot_idx);
                    continue;
                }

                // Unmodified vehicle part (pylons, weapon pods, internal bays, tracks, MG34):
                // bind its stock textures read-only so it renders cleanly instead of reusing the airframe skin.
                let cache_key = (
                    mat.raw_color_png.clone().or_else(|| mat.color_png.clone()),
                    mat.raw_normal_png.clone(),
                );
                if let Some(&cached_idx) = stock_cache.get(&cache_key) {
                    mat_to_slot[mat.index] = Some(cached_idx);
                    continue;
                }
                let raw_c = mat
                    .raw_color_png
                    .as_deref()
                    .or(mat.color_png.as_deref())
                    .and_then(|k| pack.textures.get(k));
                let raw_n = mat
                    .raw_normal_png
                    .as_deref()
                    .and_then(|k| pack.textures.get(k));
                if raw_c.is_some() || raw_n.is_some() {
                    let slot_idx = self.slots.len();
                    let mut stock_slot = TextureSlot::from_base_textures(
                        format!("stock_mat_{}", mat.index),
                        format!("Stock: {}", mat.name),
                        mat.part.clone(),
                        TextureRole::AlbedoColor,
                        raw_c,
                        raw_n,
                        None,
                        None,
                    );
                    stock_slot.is_stock_accessory = true;
                    self.slots.push(stock_slot);
                    stock_cache.insert(cache_key, slot_idx);
                    mat_to_slot[mat.index] = Some(slot_idx);
                }
            }
            self.material_to_slot = mat_to_slot;
        }

        self.mesh = tc_mesh;
        self.bvh = bvh;
        self.mesh_label = Some(pack.manifest.model_name.clone());
        self.vehicle_pack = Some(pack);
        for slot in &mut self.slots {
            slot.baked_maps = None;
        }
        self.mesh_revision = self.mesh_revision.wrapping_add(1);
        Ok(())
    }

    /// Import an external 3D model (`.glb`, `.gltf`, or `.obj`) and auto-bind its materials to
    /// existing skin slots (or create default slots if none are loaded yet).
    pub fn attach_external_mesh(&mut self, path: &Path) -> Result<()> {
        let model = load_external_mesh(path)?;
        let bvh = Bvh::new(&model.mesh);

        if self.source_dir.is_none() && self.variants.is_empty() && self.slots.len() <= 1 {
            self.title = model.name.clone();
            self.vehicle_kind = model.vehicle_kind;
            self.camo_preview.enabled = self.vehicle_kind == SkinVehicleKind::Tank;
        }

        let mut mat_to_slot = vec![None; model.materials.len().max(1)];
        for mat in &model.materials {
            let mat_l = mat.name.to_ascii_lowercase();
            let matched = self
                .slots
                .iter()
                .position(|s| s.role == TextureRole::AlbedoColor && s.part == mat.part)
                .or_else(|| {
                    self.slots.iter().position(|s| {
                        s.color_filename.as_deref().is_some_and(|f| {
                            let stem = Path::new(f)
                                .file_stem()
                                .and_then(|x| x.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            !stem.is_empty() && (mat_l.contains(&stem) || stem.contains(&mat_l))
                        })
                    })
                })
                .or(Some(self.active_slot));
            mat_to_slot[mat.index] = matched;
        }

        self.material_to_slot = mat_to_slot;
        self.mesh = model.mesh;
        self.bvh = bvh;
        self.vehicle_pack = None;
        self.mesh_label = Some(model.name);
        for slot in &mut self.slots {
            slot.baked_maps = None;
        }
        self.mesh_revision = self.mesh_revision.wrapping_add(1);
        Ok(())
    }

    /// Record an undo checkpoint for the given slot before a destructive/authoring edit.
    pub fn push_undo_for_slot(&mut self, slot_index: usize) {
        self.push_undo_for_slots(&[slot_index]);
    }

    /// Record an atomic undo checkpoint spanning multiple slots (e.g., linked cross-part 3D decals).
    pub fn push_undo_for_slots(&mut self, slot_indices: &[usize]) {
        let mut snapshots = Vec::with_capacity(slot_indices.len());
        let mut seen = std::collections::BTreeSet::new();
        for &slot_index in slot_indices {
            if !seen.insert(slot_index) {
                continue;
            }
            if let Some(slot) = self.slots.get(slot_index) {
                snapshots.push((slot_index, slot.layers.clone(), slot.active_layer));
            }
        }
        if snapshots.is_empty() {
            return;
        }
        self.undo_stack.push(UndoEntry { slots: snapshots });
        if self.undo_stack.len() > MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        let mut redo_slots = Vec::with_capacity(entry.slots.len());
        for (slot_index, layers, active_layer) in entry.slots {
            if let Some(slot) = self.slots.get_mut(slot_index) {
                let prev_layers = std::mem::replace(&mut slot.layers, layers);
                let prev_active = std::mem::replace(&mut slot.active_layer, active_layer);
                slot.recomposite();
                redo_slots.push((slot_index, prev_layers, prev_active));
            }
        }
        if redo_slots.is_empty() {
            return false;
        }
        self.redo_stack.push(UndoEntry { slots: redo_slots });
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo_stack.pop() else {
            return false;
        };
        let mut undo_slots = Vec::with_capacity(entry.slots.len());
        for (slot_index, layers, active_layer) in entry.slots {
            if let Some(slot) = self.slots.get_mut(slot_index) {
                let prev_layers = std::mem::replace(&mut slot.layers, layers);
                let prev_active = std::mem::replace(&mut slot.active_layer, active_layer);
                slot.recomposite();
                undo_slots.push((slot_index, prev_layers, prev_active));
            }
        }
        if undo_slots.is_empty() {
            return false;
        }
        self.undo_stack.push(UndoEntry { slots: undo_slots });
        true
    }

    /// Bake AO, Curvature, World Height, Up-Normal, and World-Space Position/Normal caches for every
    /// TextureSlot referenced by the active 3D mesh.
    pub fn bake_all_slot_maps(&mut self, max_dim: u32, ao_rays: u32) -> usize {
        let mut baked_count = 0usize;
        for slot_idx in 0..self.slots.len() {
            if self.slots[slot_idx].is_stock_accessory {
                continue;
            }
            let mats: Vec<usize> = self
                .material_to_slot
                .iter()
                .enumerate()
                .filter_map(|(m, &s)| (s == Some(slot_idx)).then_some(m))
                .collect();
            if mats.is_empty() {
                continue;
            }
            let (sw, sh) = (self.slots[slot_idx].width, self.slots[slot_idx].height);
            let maps = bake_slot_mesh_maps(&self.mesh, &self.bvh, &mats, sw, sh, max_dim, ao_rays);
            self.slots[slot_idx].baked_maps = Some(maps);
            self.slots[slot_idx].recomposite();
            baked_count += 1;
        }
        baked_count
    }

    /// Ensure baked world-space maps exist for a single slot (fast low-ray bake if missing).
    pub fn ensure_slot_baked_maps(&mut self, slot_idx: usize) -> bool {
        let Some(slot) = self.slots.get(slot_idx) else {
            return false;
        };
        if slot.baked_maps.is_some() {
            return true;
        }
        if slot.is_stock_accessory {
            return false;
        }
        let mats: Vec<usize> = self
            .material_to_slot
            .iter()
            .enumerate()
            .filter_map(|(m, &s)| (s == Some(slot_idx)).then_some(m))
            .collect();
        if mats.is_empty() {
            return false;
        }
        let (sw, sh) = (slot.width, slot.height);
        let maps = bake_slot_mesh_maps(&self.mesh, &self.bvh, &mats, sw, sh, 1024, 4);
        self.slots[slot_idx].baked_maps = Some(maps);
        true
    }

    /// Map a 2D UV coordinate on `slot_idx` to the opposite side of the 3D vehicle via
    /// baked world-space position/normal caches and raycasting (read-only; returns `None`
    /// if `baked_maps` have not been generated yet).
    pub fn mirror_uv_3d_readonly(&self, slot_idx: usize, uv: Vec2) -> Option<(usize, Vec2)> {
        let maps = self.slots.get(slot_idx)?.baked_maps.as_ref()?;
        let (pos, nrm) = maps.sample_world(uv.x, uv.y)?;
        let (mirror_pos, mirror_nrm) = self.mirror_point_and_normal(pos, nrm);
        let ray = Ray {
            origin: mirror_pos + mirror_nrm * 0.25,
            dir: -mirror_nrm,
        };
        let (m_slot, _, _, m_uv) = self.pick_3d(ray)?;
        Some((
            m_slot,
            Vec2::new(m_uv.x.rem_euclid(1.0), m_uv.y.rem_euclid(1.0)),
        ))
    }

    /// Map a 2D UV coordinate on `slot_idx` to the opposite side of the 3D vehicle,
    /// lazily baking `baked_maps` for `slot_idx` if needed.
    pub fn mirror_uv_3d(&mut self, slot_idx: usize, uv: Vec2) -> Option<(usize, Vec2)> {
        if !self.ensure_slot_baked_maps(slot_idx) {
            return None;
        }
        self.mirror_uv_3d_readonly(slot_idx, uv)
    }

    /// Project a decal in true 3D world space at the raycast hit point across UV seams & curved surfaces.
    ///
    /// When `span_all_parts` is `true`, creates a linked cross-part decal group across every painted
    /// vehicle part bound to the 3D mesh (e.g. tank hull + turret + gun) so one artwork flows seamlessly
    /// across part boundaries and updates in lockstep when resized or rotated.
    pub fn project_decal_3d(
        &mut self,
        ray: Ray,
        name: &str,
        image: RgbaTexture,
        mirror_x: bool,
        span_all_parts: bool,
    ) -> Option<Vec<usize>> {
        self.project_decal_3d_impl(ray, name, image, mirror_x, span_all_parts, true)
    }

    /// Same as [`Self::project_decal_3d`] but skips the initial `recomposite()` so callers that
    /// immediately override `size_m` / `depth_m` / `rotation_deg` / PBR channels only recomposite once.
    pub fn project_decal_3d_deferred(
        &mut self,
        ray: Ray,
        name: &str,
        image: RgbaTexture,
        mirror_x: bool,
        span_all_parts: bool,
    ) -> Option<Vec<usize>> {
        self.project_decal_3d_impl(ray, name, image, mirror_x, span_all_parts, false)
    }

    fn project_decal_3d_impl(
        &mut self,
        ray: Ray,
        name: &str,
        image: RgbaTexture,
        mirror_x: bool,
        span_all_parts: bool,
        recomposite_now: bool,
    ) -> Option<Vec<usize>> {
        let (hit_slot, pos, nrm, _) = self.pick_3d_stable(ray)?;

        // Collect target slots: either just the clicked part, or every bound painted vehicle part
        let target_slots: Vec<usize> =
            if span_all_parts {
                let mut set = std::collections::BTreeSet::new();
                set.insert(hit_slot);
                for slot_idx in self.material_to_slot.iter().flatten().copied() {
                    if self.slots.get(slot_idx).is_some_and(|s| {
                        !s.is_stock_accessory && s.role == TextureRole::AlbedoColor
                    }) {
                        set.insert(slot_idx);
                    }
                }
                set.into_iter().collect()
            } else {
                vec![hit_slot]
            };

        let any_missing_bake = target_slots
            .iter()
            .any(|&idx| self.slots.get(idx).is_some_and(|s| s.baked_maps.is_none()));
        if any_missing_bake {
            self.bake_all_slot_maps(1024, 8);
        }

        let group_id = if target_slots.len() > 1 {
            let id = self.next_decal_group_id;
            self.next_decal_group_id = self.next_decal_group_id.wrapping_add(1).max(1);
            Some(id)
        } else {
            None
        };

        let (lo, hi) = self.mesh.bounds();
        let default_size = ((hi - lo).length() * 0.22).max(0.15);
        let shared_img = Arc::new(image);
        let mirror_axis_z = self.vehicle_pack.is_some();

        self.push_undo_for_slots(&target_slots);
        for &slot_idx in &target_slots {
            let mut layer = SkinLayer::new_projected_decal_3d(
                if group_id.is_some() {
                    format!("3D Decal (Linked): {name}")
                } else {
                    format!("3D Decal: {name}")
                },
                name,
                RgbaTexture {
                    width: shared_img.width,
                    height: shared_img.height,
                    data: Vec::new(),
                },
                pos,
                nrm,
                default_size,
                mirror_x,
                group_id,
            );
            if let SkinLayerKind::ProjectedDecal3D {
                image: img_slot,
                mirror_axis_z: axis_slot,
                ..
            } = &mut layer.kind
            {
                *img_slot = Arc::clone(&shared_img);
                *axis_slot = mirror_axis_z;
            }
            if let Some(slot) = self.slots.get_mut(slot_idx) {
                slot.layers.push(layer);
                slot.active_layer = Some(slot.layers.len() - 1);
                if recomposite_now {
                    slot.recomposite();
                }
            }
        }
        self.active_slot = hit_slot;
        Some(target_slots)
    }

    /// Compute orthonormal `(right, up)` tangent basis on a decal plane for a surface `normal`.
    pub fn recompute_decal_basis(normal: Vec3) -> ([f32; 3], [f32; 3]) {
        let n = normal.normalize_or(Vec3::Y);
        let ref_up = if n.y.abs() < 0.92 { Vec3::Y } else { Vec3::Z };
        let right = ref_up.cross(n).normalize_or(Vec3::X);
        let up = n.cross(right).normalize_or(Vec3::Y);
        (right.to_array(), up.to_array())
    }

    /// Project a crisp vector line/stripe between two 3D surface hits as a movable/resizable
    /// non-destructive `ProjectedDecal3D` layer (seam-free across curved armor & wings).
    #[allow(clippy::too_many_arguments)]
    pub fn project_line_3d(
        &mut self,
        start_hit: (usize, Vec3, Vec3),
        end_hit: (usize, Vec3, Vec3),
        thickness_m: f32,
        color: [u8; 4],
        outline_color: [u8; 4],
        outline_width_px: f32,
        round_caps: bool,
        mirror_x: bool,
        span_all_parts: bool,
    ) -> Option<Vec<usize>> {
        let (s_slot, p0, n0) = start_hit;
        let (e_slot, p1, n1) = end_hit;
        let delta = p1 - p0;
        let len = delta.length().max(0.02);
        let thick = thickness_m.clamp(0.002, 2.0);
        let mid = (p0 + p1) * 0.5;
        let avg_n = (n0 + n1).normalize_or(n0).normalize_or(Vec3::Y);
        let right = (delta - avg_n * delta.dot(avg_n)).normalize_or(delta.normalize_or(Vec3::X));
        let up = avg_n.cross(right).normalize_or(Vec3::Y);
        let normal = right.cross(up).normalize_or(avg_n);

        let total_len = len + thick;
        let aspect = (total_len / thick).clamp(1.0, 48.0);
        let line_w = 1024u32;
        let thick_px = ((line_w as f32 / aspect).round()).clamp(24.0, 320.0);
        let img = render_line_rgba(
            line_w,
            thick_px,
            color,
            outline_color,
            outline_width_px,
            round_caps,
        )
        .ok()?;
        let display_h = thick * (img.height as f32 / thick_px);

        let target_slots: Vec<usize> =
            if span_all_parts {
                let mut set = std::collections::BTreeSet::new();
                set.insert(s_slot);
                set.insert(e_slot);
                for slot_idx in self.material_to_slot.iter().flatten().copied() {
                    if self.slots.get(slot_idx).is_some_and(|s| {
                        !s.is_stock_accessory && s.role == TextureRole::AlbedoColor
                    }) {
                        set.insert(slot_idx);
                    }
                }
                set.into_iter().collect()
            } else {
                let mut v = vec![s_slot];
                if e_slot != s_slot {
                    v.push(e_slot);
                }
                v
            };

        let any_missing_bake = target_slots
            .iter()
            .any(|&idx| self.slots.get(idx).is_some_and(|s| s.baked_maps.is_none()));
        if any_missing_bake {
            self.bake_all_slot_maps(1024, 8);
        }

        let group_id = if target_slots.len() > 1 {
            let id = self.next_decal_group_id;
            self.next_decal_group_id = self.next_decal_group_id.wrapping_add(1).max(1);
            Some(id)
        } else {
            None
        };

        let shared_img = Arc::new(img);
        let mirror_axis_z = self.vehicle_pack.is_some();
        let depth_m = (len * 0.35).clamp(0.45, 2.5);
        let block_tank_camo = self.vehicle_kind == SkinVehicleKind::Tank;

        self.push_undo_for_slots(&target_slots);
        for &slot_idx in &target_slots {
            let layer = SkinLayer {
                name: if group_id.is_some() {
                    "3D Line (Linked)".to_string()
                } else {
                    "3D Line".to_string()
                },
                visible: true,
                opacity: 1.0,
                blend_mode: LayerBlendMode::Normal,
                kind: SkinLayerKind::ProjectedDecal3D {
                    group_id,
                    source_name: "line".to_string(),
                    image: Arc::clone(&shared_img),
                    origin: mid.to_array(),
                    normal: normal.to_array(),
                    right: right.to_array(),
                    up: up.to_array(),
                    size_m: [total_len, display_h],
                    depth_m,
                    angle_cutoff_deg: 75.0,
                    rotation_deg: 0.0,
                    mirror_x,
                    mirror_axis_z,
                    block_tank_camo,
                    override_roughness: None,
                    override_metallic: None,
                    shape_spec: None,
                },
            };
            if let Some(slot) = self.slots.get_mut(slot_idx) {
                slot.layers.push(layer);
                slot.active_layer = Some(slot.layers.len() - 1);
                slot.recomposite();
            }
        }
        self.active_slot = s_slot;
        Some(target_slots)
    }

    /// Propagate edits on a linked cross-part `ProjectedDecal3D` layer to all sibling slots sharing
    /// the same `group_id` so multi-part decals stay perfectly aligned.
    pub fn sync_linked_decal_group(&mut self, source_slot_idx: usize, source_layer_idx: usize) {
        let Some(src_layer) = self
            .slots
            .get(source_slot_idx)
            .and_then(|s| s.layers.get(source_layer_idx))
        else {
            return;
        };
        let SkinLayerKind::ProjectedDecal3D {
            group_id: Some(gid),
            image,
            origin,
            normal,
            right,
            up,
            size_m,
            depth_m,
            angle_cutoff_deg,
            rotation_deg,
            mirror_x,
            mirror_axis_z,
            block_tank_camo,
            override_roughness,
            override_metallic,
            shape_spec,
            ..
        } = &src_layer.kind
        else {
            return;
        };

        let gid = *gid;
        let visible = src_layer.visible;
        let opacity = src_layer.opacity;
        let blend_mode = src_layer.blend_mode;
        let image = Arc::clone(image);
        let origin = *origin;
        let normal = *normal;
        let right = *right;
        let up = *up;
        let size_m = *size_m;
        let depth_m = *depth_m;
        let angle_cutoff_deg = *angle_cutoff_deg;
        let rotation_deg = *rotation_deg;
        let mirror_x = *mirror_x;
        let mirror_axis_z = *mirror_axis_z;
        let block_tank_camo = *block_tank_camo;
        let override_roughness = *override_roughness;
        let override_metallic = *override_metallic;
        let shape_spec = shape_spec.clone();

        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if idx == source_slot_idx {
                continue;
            }
            let mut changed = false;
            for layer in &mut slot.layers {
                if let SkinLayerKind::ProjectedDecal3D {
                    group_id: Some(other_gid),
                    image: o_image,
                    origin: o_origin,
                    normal: o_normal,
                    right: o_right,
                    up: o_up,
                    size_m: o_size,
                    depth_m: o_depth,
                    angle_cutoff_deg: o_angle,
                    rotation_deg: o_rot,
                    mirror_x: o_mirror,
                    mirror_axis_z: o_axis_z,
                    block_tank_camo: o_block,
                    override_roughness: o_r,
                    override_metallic: o_m,
                    shape_spec: o_spec,
                    ..
                } = &mut layer.kind
                {
                    if *other_gid == gid {
                        layer.visible = visible;
                        layer.opacity = opacity;
                        layer.blend_mode = blend_mode;
                        *o_image = Arc::clone(&image);
                        *o_origin = origin;
                        *o_normal = normal;
                        *o_right = right;
                        *o_up = up;
                        *o_size = size_m;
                        *o_depth = depth_m;
                        *o_angle = angle_cutoff_deg;
                        *o_rot = rotation_deg;
                        *o_mirror = mirror_x;
                        *o_axis_z = mirror_axis_z;
                        *o_block = block_tank_camo;
                        *o_r = override_roughness;
                        *o_m = override_metallic;
                        *o_spec = shape_spec.clone();
                        changed = true;
                    }
                }
            }
            if changed {
                slot.recomposite();
            }
        }
    }

    /// Re-rasterize a non-destructive vector shape layer at its current aspect ratio and sync linked siblings.
    pub fn rerasterize_shape_layer(&mut self, slot_idx: usize, layer_idx: usize) -> bool {
        let Some(layer) = self
            .slots
            .get(slot_idx)
            .and_then(|s| s.layers.get(layer_idx))
        else {
            return false;
        };
        let (spec, aspect, is_3d) = match &layer.kind {
            SkinLayerKind::Decal {
                scale_uv,
                shape_spec: Some(spec),
                ..
            } => (
                spec.clone(),
                (scale_uv[0] / scale_uv[1].max(0.001)).clamp(0.15, 6.5),
                false,
            ),
            SkinLayerKind::ProjectedDecal3D {
                size_m,
                shape_spec: Some(spec),
                ..
            } => (
                spec.clone(),
                (size_m[0] / size_m[1].max(0.001)).clamp(0.15, 6.5),
                true,
            ),
            _ => return false,
        };
        let Ok(tex) = render_shape_spec_rgba(&spec, aspect, 1024) else {
            return false;
        };
        let shared = Arc::new(tex);
        let label = spec.kind.label();
        if let Some(slot) = self.slots.get_mut(slot_idx)
            && let Some(layer) = slot.layers.get_mut(layer_idx)
        {
            match &mut layer.kind {
                SkinLayerKind::Decal {
                    image, source_name, ..
                }
                | SkinLayerKind::ProjectedDecal3D {
                    image, source_name, ..
                } => {
                    *image = Arc::clone(&shared);
                    *source_name = label.to_string();
                }
                _ => return false,
            }
            slot.recomposite();
        }
        if is_3d {
            self.sync_linked_decal_group(slot_idx, layer_idx);
        }
        true
    }

    /// Remove a layer from `slot_idx`; if it belongs to a linked cross-part 3D decal group, also
    /// remove its linked siblings across other vehicle parts.
    pub fn remove_layer_at(&mut self, slot_idx: usize, layer_idx: usize) {
        let linked_gid = self
            .slots
            .get(slot_idx)
            .and_then(|s| s.layers.get(layer_idx))
            .and_then(|l| match &l.kind {
                SkinLayerKind::ProjectedDecal3D { group_id, .. } => *group_id,
                _ => None,
            });

        let undo_slots: Vec<usize> = if let Some(gid) = linked_gid {
            self.slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    if i == slot_idx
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
            vec![slot_idx]
        };
        self.push_undo_for_slots(&undo_slots);
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            if layer_idx < slot.layers.len() {
                slot.layers.remove(layer_idx);
                slot.active_layer = slot.layers.len().checked_sub(1);
                slot.recomposite();
            }
        }

        if let Some(gid) = linked_gid {
            for (idx, slot) in self.slots.iter_mut().enumerate() {
                if idx == slot_idx {
                    continue;
                }
                let before = slot.layers.len();
                slot.layers.retain(|l| {
                    !matches!(
                        &l.kind,
                        SkinLayerKind::ProjectedDecal3D {
                            group_id: Some(other),
                            ..
                        } if *other == gid
                    )
                });
                if slot.layers.len() != before {
                    slot.active_layer = slot.layers.len().checked_sub(1);
                    slot.recomposite();
                }
            }
        }
    }

    /// Manually rebind a 3D mesh material index to a `TextureSlot` (essential for `.glb`/`.obj`
    /// models whose material names don't match War Thunder's `.blk` naming conventions).
    pub fn rebind_material_slot(&mut self, material_idx: usize, target_slot: Option<usize>) {
        if material_idx >= self.material_to_slot.len() {
            self.material_to_slot.resize(material_idx + 1, None);
        }
        let prev = self.material_to_slot[material_idx];
        if prev == target_slot {
            return;
        }
        self.material_to_slot[material_idx] = target_slot;
        if let Some(old_s) = prev {
            if let Some(s) = self.slots.get_mut(old_s) {
                s.baked_maps = None;
            }
        }
        if let Some(new_s) = target_slot {
            if let Some(s) = self.slots.get_mut(new_s) {
                s.baked_maps = None;
            }
        }
        self.mesh_revision = self.mesh_revision.wrapping_add(1);
    }

    /// Raycast into the 3D mesh and return `(slot_index, world_pos, world_normal, uv)`.
    pub fn pick_3d(&self, ray: Ray) -> Option<(usize, Vec3, Vec3, Vec2)> {
        let hit = self.bvh.closest(ray.origin, ray.dir, f32::MAX)?;
        let tri = self.mesh.tri(hit.tri as usize)?;
        let w = 1.0 - hit.u - hit.v;
        let pos = self.mesh.positions[tri[0]] * w
            + self.mesh.positions[tri[1]] * hit.u
            + self.mesh.positions[tri[2]] * hit.v;
        let nrm = (self.mesh.normals[tri[0]] * w
            + self.mesh.normals[tri[1]] * hit.u
            + self.mesh.normals[tri[2]] * hit.v)
            .normalize_or(Vec3::Y);
        let uv = self.mesh.uvs[tri[0]] * w
            + self.mesh.uvs[tri[1]] * hit.u
            + self.mesh.uvs[tri[2]] * hit.v;
        let mat_idx = self.mesh.material_of(hit.tri as usize).unwrap_or(0);
        let slot_idx = self
            .material_to_slot
            .get(mat_idx)
            .and_then(|&s| s)
            .unwrap_or(self.active_slot);
        Some((slot_idx, pos, nrm, uv))
    }

    /// Raycast into the 3D mesh, stabilizing the surface normal if the click grazed a tiny
    /// bolt/rivet/bevel triangle (`area < 0.004 m^2`) so decals & shapes lie flat on armor/wings.
    pub fn pick_3d_stable(&self, ray: Ray) -> Option<(usize, Vec3, Vec3, Vec2)> {
        let hit = self.bvh.closest(ray.origin, ray.dir, f32::MAX)?;
        let tri = self.mesh.tri(hit.tri as usize)?;
        let p0 = self.mesh.positions[tri[0]];
        let p1 = self.mesh.positions[tri[1]];
        let p2 = self.mesh.positions[tri[2]];
        let w = 1.0 - hit.u - hit.v;
        let pos = p0 * w + p1 * hit.u + p2 * hit.v;
        let mut nrm = (self.mesh.normals[tri[0]] * w
            + self.mesh.normals[tri[1]] * hit.u
            + self.mesh.normals[tri[2]] * hit.v)
            .normalize_or(Vec3::Y);
        let uv = self.mesh.uvs[tri[0]] * w
            + self.mesh.uvs[tri[1]] * hit.u
            + self.mesh.uvs[tri[2]] * hit.v;
        let mat_idx = self.mesh.material_of(hit.tri as usize).unwrap_or(0);
        let slot_idx = self
            .material_to_slot
            .get(mat_idx)
            .and_then(|&s| s)
            .unwrap_or(self.active_slot);

        let mut best_area = 0.5 * (p1 - p0).cross(p2 - p0).length();
        if best_area < 0.004 {
            let dir = ray.dir.normalize_or(Vec3::NEG_Z);
            let helper = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
            let t = dir.cross(helper).normalize_or(Vec3::X);
            let b = dir.cross(t).normalize_or(Vec3::Y);
            for offset in [t * 0.025, -t * 0.025, b * 0.025, -b * 0.025] {
                let probe_origin = ray.origin + offset;
                let Some(ph) = self.bvh.closest(probe_origin, dir, f32::MAX) else {
                    continue;
                };
                let Some(ptri) = self.mesh.tri(ph.tri as usize) else {
                    continue;
                };
                let pmat = self.mesh.material_of(ph.tri as usize).unwrap_or(0);
                let pslot = self
                    .material_to_slot
                    .get(pmat)
                    .and_then(|&s| s)
                    .unwrap_or(self.active_slot);
                if pslot != slot_idx {
                    continue;
                }
                let q0 = self.mesh.positions[ptri[0]];
                let q1 = self.mesh.positions[ptri[1]];
                let q2 = self.mesh.positions[ptri[2]];
                let pw = 1.0 - ph.u - ph.v;
                let ppos = q0 * pw + q1 * ph.u + q2 * ph.v;
                if (ppos - pos).length() > 0.15 {
                    continue;
                }
                let area = 0.5 * (q1 - q0).cross(q2 - q0).length();
                if area > best_area {
                    best_area = area;
                    nrm = (self.mesh.normals[ptri[0]] * pw
                        + self.mesh.normals[ptri[1]] * ph.u
                        + self.mesh.normals[ptri[2]] * ph.v)
                        .normalize_or(nrm);
                }
            }
        }
        Some((slot_idx, pos, nrm, uv))
    }

    /// Move a layer up (higher draw order) in `slot_idx`.
    pub fn move_layer_up(&mut self, slot_idx: usize, layer_idx: usize) -> bool {
        let can_move = self
            .slots
            .get(slot_idx)
            .is_some_and(|s| layer_idx + 1 < s.layers.len());
        if !can_move {
            return false;
        }
        self.push_undo_for_slot(slot_idx);
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.layers.swap(layer_idx, layer_idx + 1);
            slot.active_layer = Some(layer_idx + 1);
            slot.recomposite();
        }
        true
    }

    /// Move a layer down (lower draw order) in `slot_idx`.
    pub fn move_layer_down(&mut self, slot_idx: usize, layer_idx: usize) -> bool {
        let can_move = self
            .slots
            .get(slot_idx)
            .is_some_and(|s| layer_idx > 0 && layer_idx < s.layers.len());
        if !can_move {
            return false;
        }
        self.push_undo_for_slot(slot_idx);
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.layers.swap(layer_idx, layer_idx - 1);
            slot.active_layer = Some(layer_idx - 1);
            slot.recomposite();
        }
        true
    }

    /// Duplicate a layer right above itself (Paint.NET `Ctrl+Shift+D`).
    pub fn duplicate_layer(&mut self, slot_idx: usize, layer_idx: usize) -> bool {
        let Some(mut dup) = self
            .slots
            .get(slot_idx)
            .and_then(|s| s.layers.get(layer_idx))
            .cloned()
        else {
            return false;
        };
        dup.name = format!("{} (Copy)", dup.name);
        if let SkinLayerKind::ProjectedDecal3D { group_id, .. } = &mut dup.kind {
            *group_id = None;
        }
        self.push_undo_for_slot(slot_idx);
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            let insert_at = (layer_idx + 1).min(slot.layers.len());
            slot.layers.insert(insert_at, dup);
            slot.active_layer = Some(insert_at);
            slot.recomposite();
        }
        true
    }

    /// Merge `layer_idx` down into `layer_idx - 1` (Paint.NET `Ctrl+M`) when both are Paint layers.
    pub fn merge_layer_down(&mut self, slot_idx: usize, layer_idx: usize) -> bool {
        let can_merge = self.slots.get(slot_idx).is_some_and(|s| {
            layer_idx > 0
                && layer_idx < s.layers.len()
                && matches!(s.layers[layer_idx].kind, SkinLayerKind::Paint { .. })
                && matches!(s.layers[layer_idx - 1].kind, SkinLayerKind::Paint { .. })
        });
        if !can_merge {
            return false;
        }
        self.push_undo_for_slot(slot_idx);
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            let top = slot.layers.remove(layer_idx);
            let op = if top.visible {
                top.opacity.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mode = top.blend_mode;
            if let (
                SkinLayerKind::Paint {
                    color_rgba: top_c,
                    roughness_ra: top_r,
                    metallic_ma: top_m,
                    camo_mask_ca: top_cm,
                },
                SkinLayerKind::Paint {
                    color_rgba: bot_c,
                    roughness_ra: bot_r,
                    metallic_ma: bot_m,
                    camo_mask_ca: bot_cm,
                },
            ) = (&top.kind, &mut slot.layers[layer_idx - 1].kind)
                && op > 0.0
            {
                let px = (slot.width as usize) * (slot.height as usize);
                for i in 0..px {
                    let sa = (f32::from(top_c[i * 4 + 3]) / 255.0) * op;
                    if sa > 0.0 {
                        let da = f32::from(bot_c[i * 4 + 3]) / 255.0;
                        let out_a = sa + da * (1.0 - sa);
                        if out_a > 0.0 {
                            for k in 0..3 {
                                let blended = if da > 0.0 {
                                    blend_channel(mode, bot_c[i * 4 + k], top_c[i * 4 + k], 1.0)
                                } else {
                                    top_c[i * 4 + k]
                                };
                                let c = (f32::from(blended) * sa
                                    + f32::from(bot_c[i * 4 + k]) * da * (1.0 - sa))
                                    / out_a;
                                bot_c[i * 4 + k] = c.round().clamp(0.0, 255.0) as u8;
                            }
                            bot_c[i * 4 + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                    let ra = (f32::from(top_r[i * 2 + 1]) / 255.0) * op;
                    if ra > 0.0 {
                        bot_r[i * 2] = top_r[i * 2];
                        bot_r[i * 2 + 1] = bot_r[i * 2 + 1].max((ra * 255.0).round() as u8);
                    }
                    let ma = (f32::from(top_m[i * 2 + 1]) / 255.0) * op;
                    if ma > 0.0 {
                        bot_m[i * 2] = top_m[i * 2];
                        bot_m[i * 2 + 1] = bot_m[i * 2 + 1].max((ma * 255.0).round() as u8);
                    }
                    let ca = (f32::from(top_cm[i * 2 + 1]) / 255.0) * op;
                    if ca > 0.0 {
                        bot_cm[i * 2] = top_cm[i * 2];
                        bot_cm[i * 2 + 1] = bot_cm[i * 2 + 1].max((ca * 255.0).round() as u8);
                    }
                }
            }
            slot.active_layer = Some(layer_idx - 1);
            slot.recomposite();
        }
        true
    }

    fn mirror_point_and_normal(&self, pos: Vec3, nrm: Vec3) -> (Vec3, Vec3) {
        if self.vehicle_pack.is_some() {
            // Dagor Engine `.wtveh` models use +X forward, +Y up, ±Z left/right symmetry
            (
                Vec3::new(pos.x, pos.y, -pos.z),
                Vec3::new(nrm.x, nrm.y, -nrm.z).normalize_or(Vec3::Y),
            )
        } else {
            (
                Vec3::new(-pos.x, pos.y, pos.z),
                Vec3::new(-nrm.x, nrm.y, nrm.z).normalize_or(Vec3::Y),
            )
        }
    }

    /// Paint or erase a continuous 3D stroke segment with dirty-rect partial recompositing
    /// (at most once per touched slot) and automatic ray subdivision across UV seams & parts.
    pub fn paint_3d_stroke(
        &mut self,
        from_ray: Option<Ray>,
        to_ray: Ray,
        prev_primary: Option<(usize, Vec2)>,
        prev_mirror: Option<(usize, Vec2)>,
        brush: BrushSettings,
        erase: bool,
    ) -> (bool, Option<(usize, Vec2)>, Option<(usize, Vec2)>) {
        let mut dirty_slots: Vec<(usize, DirtyRect)> = Vec::new();
        let mut add_dirty = |slot_idx: usize, d: DirtyRect| {
            if let Some((_, existing)) = dirty_slots.iter_mut().find(|(s, _)| *s == slot_idx) {
                *existing = existing.union(d);
            } else {
                dirty_slots.push((slot_idx, d));
            }
        };

        let target_layer_for = |slot: &mut TextureSlot| -> Option<usize> {
            if erase {
                slot.active_layer.filter(|&i| {
                    matches!(
                        slot.layers.get(i).map(|l| &l.kind),
                        Some(SkinLayerKind::Paint { .. })
                    )
                })
            } else {
                Some(slot.ensure_active_paint_layer())
            }
        };

        let Some((hit_slot, hit_pos, hit_nrm, hit_uv)) = self.pick_3d(to_ray) else {
            return (false, None, None);
        };

        // Stamp primary stroke (connecting previous UV directly when on same island, or subdividing rays across seams)
        let same_island =
            prev_primary.is_some_and(|(ps, puv)| ps == hit_slot && puv.distance(hit_uv) < 0.14);
        if same_island {
            if let Some((_, puv)) = prev_primary
                && let Some(slot) = self.slots.get_mut(hit_slot)
                && let Some(lidx) = target_layer_for(slot)
                && let Some(d) = slot.stamp_uv_line_raw(lidx, puv, hit_uv, brush, erase)
            {
                add_dirty(hit_slot, d);
            }
        } else if let Some(r0) = from_ray {
            let mut last_hit: Option<(usize, Vec2)> = prev_primary;
            let samples = 10usize;
            for step in 1..=samples {
                let t = step as f32 / samples as f32;
                let ray = if step == samples {
                    to_ray
                } else {
                    Ray {
                        origin: r0.origin.lerp(to_ray.origin, t),
                        dir: r0.dir.lerp(to_ray.dir, t).normalize_or(to_ray.dir),
                    }
                };
                if let Some((s, _, _, uv)) = self.pick_3d(ray) {
                    let from_uv = last_hit
                        .filter(|&(ls, luv)| ls == s && luv.distance(uv) < 0.14)
                        .map(|(_, luv)| luv)
                        .unwrap_or(uv);
                    if let Some(slot) = self.slots.get_mut(s)
                        && let Some(lidx) = target_layer_for(slot)
                        && let Some(d) = slot.stamp_uv_line_raw(lidx, from_uv, uv, brush, erase)
                    {
                        add_dirty(s, d);
                    }
                    last_hit = Some((s, uv));
                }
            }
        } else if let Some(slot) = self.slots.get_mut(hit_slot)
            && let Some(lidx) = target_layer_for(slot)
            && let Some(d) = slot.stamp_dab_internal(lidx, hit_uv, brush, erase)
        {
            add_dirty(hit_slot, d);
        }

        let mut next_mirror = None;
        if brush.symmetry_x {
            let (mirror_pos, mirror_nrm) = self.mirror_point_and_normal(hit_pos, hit_nrm);
            let mirror_ray = Ray {
                origin: mirror_pos + mirror_nrm * 0.25,
                dir: -mirror_nrm,
            };
            if let Some((m_slot, _, _, m_uv)) = self.pick_3d(mirror_ray) {
                let from_m = prev_mirror
                    .filter(|&(ms, muv)| ms == m_slot && muv.distance(m_uv) < 0.14)
                    .map(|(_, muv)| muv)
                    .unwrap_or(m_uv);
                if let Some(slot) = self.slots.get_mut(m_slot)
                    && let Some(lidx) = target_layer_for(slot)
                    && let Some(d) = slot.stamp_uv_line_raw(lidx, from_m, m_uv, brush, erase)
                {
                    add_dirty(m_slot, d);
                }
                next_mirror = Some((m_slot, m_uv));
            }
        }

        let mr_changed = erase || brush.paint_roughness || brush.paint_metallic;
        let changed = !dirty_slots.is_empty();
        for (slot_idx, dirty) in dirty_slots {
            if let Some(slot) = self.slots.get_mut(slot_idx) {
                slot.recomposite_rect(dirty, mr_changed);
            }
        }
        (changed, Some((hit_slot, hit_uv)), next_mirror)
    }

    /// Paint in 3D via raycast, mirroring symmetrically across `Z = 0` on `.wtveh` vehicles (`X = 0` otherwise).
    pub fn paint_3d(&mut self, ray: Ray, brush: BrushSettings) -> bool {
        self.paint_3d_stroke(None, ray, None, None, brush, false).0
    }

    /// Erase paint in 3D via raycast (Paint.NET Eraser on 3D model, with symmetry support).
    pub fn erase_3d(&mut self, ray: Ray, brush: BrushSettings) -> bool {
        self.paint_3d_stroke(None, ray, None, None, brush, true).0
    }

    /// Sample the composited RGB color directly from the 3D vehicle surface (Paint.NET Color Picker).
    pub fn pick_color_3d(&self, ray: Ray) -> Option<[u8; 3]> {
        let (slot_idx, _, _, uv) = self.pick_3d(ray)?;
        self.slots
            .get(slot_idx)
            .map(|s| s.sample_composited_rgb(uv))
    }

    /// Contiguous Paint Bucket flood fill triggered by clicking on the 3D vehicle model.
    pub fn flood_fill_3d(&mut self, ray: Ray, brush: BrushSettings, tolerance_pct: f32) -> bool {
        let Some((slot_idx, pos, nrm, uv)) = self.pick_3d(ray) else {
            return false;
        };
        self.push_undo_for_slot(slot_idx);
        let mut changed = false;
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            changed |= slot.flood_fill_uv(uv, brush, tolerance_pct);
        }
        if brush.symmetry_x {
            let (mirror_pos, mirror_nrm) = self.mirror_point_and_normal(pos, nrm);
            let mirror_ray = Ray {
                origin: mirror_pos + mirror_nrm * 0.25,
                dir: -mirror_nrm,
            };
            if let Some((m_slot, _, _, m_uv)) = self.pick_3d(mirror_ray)
                && let Some(slot) = self.slots.get_mut(m_slot)
            {
                changed |= slot.flood_fill_uv(m_uv, brush, tolerance_pct);
            }
        }
        changed
    }

    /// Refresh cached battle-damage preview buffers for all damage-enabled slots.
    pub fn refresh_active_damage_previews(&mut self) {
        if !self.preview_damaged {
            return;
        }
        for slot in &mut self.slots {
            if !slot.is_stock_accessory && slot.damage_settings.enabled {
                let _ = slot.ensure_damage_preview();
            }
        }
    }

    /// Export all modified textures + multi-variant `.blk` files to a `UserSkins/<name>` directory.
    pub fn export_to_userskins(
        &self,
        out_dir: &Path,
        options: ExportOptions,
    ) -> Result<Vec<PathBuf>> {
        fs::create_dir_all(out_dir)?;
        let mut written = Vec::new();
        let ext = match options.format {
            wt_dds::ExportFormat::DdsBc3 | wt_dds::ExportFormat::DdsBc7 => "dds",
            wt_dds::ExportFormat::Tga32 => "tga",
            wt_dds::ExportFormat::Png32 => "png",
        };

        let mut renamed_files: BTreeMap<String, String> = BTreeMap::new();
        // Per-slot stem -> (exported _c_dmg filename, exported _n_dmg filename)
        let mut dmg_outputs_by_stem: BTreeMap<String, (Option<String>, Option<String>)> =
            BTreeMap::new();
        for slot in &self.slots {
            if slot.is_stock_accessory {
                continue;
            }
            if let Some(ref c_name) = slot.color_filename {
                let target_name = swap_extension(c_name, ext);
                let out_path = out_dir.join(&target_name);
                let tex = slot.export_color_texture()?;
                write_texture(&tex, &out_path, options)?;
                renamed_files.insert(c_name.clone(), target_name);
                written.push(out_path);
            }
            if let Some(ref n_name) = slot.normal_filename {
                let target_name = swap_extension(n_name, ext);
                let out_path = out_dir.join(&target_name);
                let tex = slot.export_dagor_normal_texture()?;
                write_texture(&tex, &out_path, options)?;
                renamed_files.insert(n_name.clone(), target_name);
                written.push(out_path);
            }
            if slot.damage_settings.enabled && slot.role == TextureRole::AlbedoColor {
                let mut exported_c_dmg = None;
                let mut exported_n_dmg = None;
                if let Some(target_name) = slot.derived_damage_color_filename(ext) {
                    let out_path = out_dir.join(&target_name);
                    let tex = slot.export_damage_color_texture()?;
                    write_texture(&tex, &out_path, options)?;
                    if let Some(ref orig) = slot.damage_color_filename {
                        renamed_files.insert(orig.clone(), target_name.clone());
                    }
                    exported_c_dmg = Some(target_name);
                    written.push(out_path);
                }
                if let Some(target_name) = slot.derived_damage_normal_filename(ext) {
                    let out_path = out_dir.join(&target_name);
                    let tex = slot.export_damage_dagor_normal_texture()?;
                    write_texture(&tex, &out_path, options)?;
                    if let Some(ref orig) = slot.damage_normal_filename {
                        renamed_files.insert(orig.clone(), target_name.clone());
                    }
                    exported_n_dmg = Some(target_name);
                    written.push(out_path);
                }
                if exported_c_dmg.is_some() || exported_n_dmg.is_some() {
                    dmg_outputs_by_stem.insert(
                        slot.id.to_ascii_lowercase(),
                        (exported_c_dmg, exported_n_dmg),
                    );
                }
            }
        }

        // Write every configured variant `.blk` file
        for v in &self.variants {
            let mut items = vec![BlkItem::Param {
                key: "name".into(),
                type_tag: "t".into(),
                value: v.skin_name.clone(),
            }];
            let mut existing_froms: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for m in &v.mappings {
                existing_froms.insert(m.from.to_ascii_lowercase());
                let to_name = renamed_files
                    .get(&m.to)
                    .cloned()
                    .unwrap_or_else(|| swap_extension(&m.to, ext));
                let mut block_items = vec![
                    BlkItem::Param {
                        key: "from".into(),
                        type_tag: "t".into(),
                        value: m.from.clone(),
                    },
                    BlkItem::Param {
                        key: "to".into(),
                        type_tag: "t".into(),
                        value: to_name,
                    },
                ];
                if let Some(p) = &m.param {
                    block_items.push(BlkItem::Param {
                        key: "param".into(),
                        type_tag: "t".into(),
                        value: p.clone(),
                    });
                }
                items.push(BlkItem::Block {
                    name: match m.kind {
                        MappingKind::ReplaceTex => "replace_tex".into(),
                        MappingKind::SetTex => "set_tex".into(),
                    },
                    items: block_items,
                });
            }
            // Auto-append missing `*_c_dmg*` / `*_n_dmg*` replace_tex entries for damage-enabled slots
            for m in &v.mappings {
                let stem = mapping_pair_stem(&m.from);
                let Some((c_dmg_to, n_dmg_to)) = dmg_outputs_by_stem.get(&stem) else {
                    continue;
                };
                if m.role == TextureRole::AlbedoColor
                    && let Some(to_name) = c_dmg_to
                {
                    let from_dmg = format!("{}_dmg*", m.from.trim_end_matches('*'));
                    if existing_froms.insert(from_dmg.to_ascii_lowercase()) {
                        items.push(BlkItem::Block {
                            name: "replace_tex".into(),
                            items: vec![
                                BlkItem::Param {
                                    key: "from".into(),
                                    type_tag: "t".into(),
                                    value: from_dmg,
                                },
                                BlkItem::Param {
                                    key: "to".into(),
                                    type_tag: "t".into(),
                                    value: to_name.clone(),
                                },
                            ],
                        });
                    }
                }
                if m.role == TextureRole::PackedNormal
                    && let Some(to_name) = n_dmg_to
                {
                    let from_dmg = format!("{}_dmg*", m.from.trim_end_matches('*'));
                    if existing_froms.insert(from_dmg.to_ascii_lowercase()) {
                        items.push(BlkItem::Block {
                            name: "replace_tex".into(),
                            items: vec![
                                BlkItem::Param {
                                    key: "from".into(),
                                    type_tag: "t".into(),
                                    value: from_dmg,
                                },
                                BlkItem::Param {
                                    key: "to".into(),
                                    type_tag: "t".into(),
                                    value: to_name.clone(),
                                },
                            ],
                        });
                    }
                }
            }
            let doc = BlkDocument { items };
            let blk_path = out_dir.join(format!("{}.blk", v.variant_id));
            doc.write_to_file(&blk_path)?;
            written.push(blk_path);
        }

        Ok(written)
    }

    /// Export all modified textures + multi-variant `.blk` files into a ready-to-upload WT Live `.zip` bundle.
    pub fn export_wt_live_zip(&self, out_zip: &Path, options: ExportOptions) -> Result<usize> {
        let tmp_dir =
            std::env::temp_dir().join(format!("rivetline_publish_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_dir);
        let files = self.export_to_userskins(&tmp_dir, options)?;

        if let Some(parent) = out_zip.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = File::create(out_zip)?;
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let root_folder = self.title.replace(['/', '\\', ':'], "_");

        for f in &files {
            if let Some(fname) = f.file_name().and_then(|s| s.to_str()) {
                let bytes = fs::read(f)?;
                zip.start_file(format!("{root_folder}/{fname}"), opts)?;
                zip.write_all(&bytes)?;
            }
        }
        zip.finish()?;
        let _ = fs::remove_dir_all(&tmp_dir);
        Ok(files.len())
    }

    /// Save the project to a portable `.wtskin` ZIP archive.
    pub fn save_wtskin(&self, path: &Path) -> Result<()> {
        #[derive(Serialize)]
        struct SavedProject<'a> {
            schema_version: u32,
            title: &'a str,
            vehicle_kind: SkinVehicleKind,
            camo_preview: TankCamoPreviewParams,
            variants: &'a [VariantTarget],
            slots: Vec<SavedSlot<'a>>,
        }
        #[derive(Serialize)]
        struct SavedSlot<'a> {
            id: &'a str,
            label: &'a str,
            part: &'a VehiclePart,
            role: TextureRole,
            width: u32,
            height: u32,
            color_filename: &'a Option<String>,
            normal_filename: &'a Option<String>,
            damage_color_filename: &'a Option<String>,
            damage_normal_filename: &'a Option<String>,
            damage_settings: DamageSettings,
            preserve_factory_normals: bool,
        }

        let file = File::create(path)?;
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let saved = SavedProject {
            schema_version: 1,
            title: &self.title,
            vehicle_kind: self.vehicle_kind,
            camo_preview: self.camo_preview,
            variants: &self.variants,
            slots: self
                .slots
                .iter()
                .filter(|s| !s.is_stock_accessory)
                .map(|s| SavedSlot {
                    id: &s.id,
                    label: &s.label,
                    part: &s.part,
                    role: s.role,
                    width: s.width,
                    height: s.height,
                    color_filename: &s.color_filename,
                    normal_filename: &s.normal_filename,
                    damage_color_filename: &s.damage_color_filename,
                    damage_normal_filename: &s.damage_normal_filename,
                    damage_settings: s.damage_settings,
                    preserve_factory_normals: s.preserve_factory_normals,
                })
                .collect(),
        };

        zip.start_file("project.json", opts)?;
        serde_json::to_writer_pretty(&mut zip, &saved)?;

        for (i, slot) in self
            .slots
            .iter()
            .filter(|s| !s.is_stock_accessory)
            .enumerate()
        {
            let c_tex = slot.export_color_texture()?;
            write_png_zip(&mut zip, &format!("slots/slot{i}_c.png"), &c_tex, opts)?;
            let n_tex = slot.export_dagor_normal_texture()?;
            write_png_zip(&mut zip, &format!("slots/slot{i}_n.png"), &n_tex, opts)?;
        }

        zip.finish()?;
        Ok(())
    }

    /// Load a portable `.wtskin` ZIP archive.
    pub fn load_wtskin(path: &Path) -> Result<Self> {
        #[derive(Deserialize)]
        struct LoadedProject {
            title: String,
            vehicle_kind: SkinVehicleKind,
            camo_preview: TankCamoPreviewParams,
            variants: Vec<VariantTarget>,
            slots: Vec<LoadedSlot>,
        }
        #[derive(Deserialize)]
        struct LoadedSlot {
            id: String,
            label: String,
            part: VehiclePart,
            role: TextureRole,
            color_filename: Option<String>,
            normal_filename: Option<String>,
            #[serde(default)]
            damage_color_filename: Option<String>,
            #[serde(default)]
            damage_normal_filename: Option<String>,
            #[serde(default)]
            damage_settings: DamageSettings,
            preserve_factory_normals: bool,
        }

        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut archive = ZipArchive::new(BufReader::new(file))?;
        let meta: LoadedProject = serde_json::from_reader(archive.by_name("project.json")?)?;

        let mut slots = Vec::with_capacity(meta.slots.len());
        let mut camo_swatch_slot = None;
        for (i, s) in meta.slots.into_iter().enumerate() {
            let c_tex = read_png_zip(&mut archive, &format!("slots/slot{i}_c.png"))?;
            let n_tex = read_png_zip(&mut archive, &format!("slots/slot{i}_n.png"))?;
            if s.role == TextureRole::CamoSwatch {
                camo_swatch_slot = Some(slots.len());
            }
            let mut slot = TextureSlot::from_base_textures(
                s.id,
                s.label,
                s.part,
                s.role,
                Some(&c_tex),
                Some(&n_tex),
                s.color_filename,
                s.normal_filename,
            );
            slot.damage_color_filename = s.damage_color_filename;
            slot.damage_normal_filename = s.damage_normal_filename;
            slot.damage_settings = s.damage_settings;
            slot.preserve_factory_normals = s.preserve_factory_normals;
            slot.recomposite();
            slots.push(slot);
        }

        let mut mesh = primitives::preview_orb();
        mesh.compute_tangents();
        let bvh = Bvh::new(&mesh);
        let mat_count = mesh.materials.len().max(1);
        let active_slot = slots
            .iter()
            .position(|s| s.role == TextureRole::AlbedoColor)
            .unwrap_or(0);

        Ok(Self {
            title: meta.title,
            source_dir: None,
            vehicle_kind: meta.vehicle_kind,
            vehicle_pack: None,
            mesh_label: None,
            mesh,
            bvh,
            material_to_slot: vec![Some(active_slot); mat_count],
            slots,
            active_slot,
            camo_swatch_slot,
            variants: meta.variants,
            camo_preview: meta.camo_preview,
            preview_damaged: false,
            mesh_revision: 1,
            next_decal_group_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        })
    }
}

fn swap_extension(name: &str, new_ext: &str) -> String {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    format!("{stem}.{new_ext}")
}

fn write_png_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    rel: &str,
    tex: &RgbaTexture,
    opts: SimpleFileOptions,
) -> Result<()> {
    let img = RgbaImage::from_raw(tex.width, tex.height, tex.data.clone())
        .ok_or_else(|| anyhow!("invalid RGBA buffer for `{rel}`"))?;
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)?;
    zip.start_file(rel, opts)?;
    zip.write_all(&buf.into_inner())?;
    Ok(())
}

fn read_png_zip<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    rel: &str,
) -> Result<RgbaTexture> {
    let mut entry = archive.by_name(rel)?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    let img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)?.to_rgba8();
    Ok(RgbaTexture::from_rgba_image(img))
}

pub(crate) fn sample_bilinear_rgba(img: &RgbaTexture, x: f32, y: f32) -> [u8; 4] {
    let w = img.width as i32;
    let h = img.height as i32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    // Sample in premultiplied alpha space so white/silver text & outlines never get dark fringes
    let get = |xi: i32, yi: i32| -> [f32; 4] {
        let xc = xi.clamp(0, w - 1) as usize;
        let yc = yi.clamp(0, h - 1) as usize;
        let o = (yc * img.width as usize + xc) * 4;
        let a = f32::from(img.data[o + 3]) / 255.0;
        [
            f32::from(img.data[o]) * a,
            f32::from(img.data[o + 1]) * a,
            f32::from(img.data[o + 2]) * a,
            f32::from(img.data[o + 3]),
        ]
    };
    let a = get(x0, y0);
    let b = get(x0 + 1, y0);
    let c = get(x0, y0 + 1);
    let d = get(x0 + 1, y0 + 1);
    let lerp = |k: usize| {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bot = c[k] + (d[k] - c[k]) * fx;
        top + (bot - top) * fy
    };
    let out_a = lerp(3);
    if out_a <= 0.5 {
        return [0, 0, 0, 0];
    }
    let inv_a = 255.0 / out_a;
    [
        (lerp(0) * inv_a).round().clamp(0.0, 255.0) as u8,
        (lerp(1) * inv_a).round().clamp(0.0, 255.0) as u8,
        (lerp(2) * inv_a).round().clamp(0.0, 255.0) as u8,
        out_a.round().clamp(0.0, 255.0) as u8,
    ]
}

pub(crate) fn sample_decal_supersampled(
    img: &RgbaTexture,
    x: f32,
    y: f32,
    du: f32,
    dv: f32,
) -> [u8; 4] {
    // Rotated 2x2 sub-sample grid in premultiplied RGBA to keep downscaled decals razor sharp
    const OFFSETS: [(f32, f32); 4] = [(-0.28, -0.14), (0.14, -0.28), (0.28, 0.14), (-0.14, 0.28)];
    let mut acc = [0.0f32; 4];
    for (ox, oy) in OFFSETS {
        let s = sample_bilinear_rgba(img, x + ox * du, y + oy * dv);
        let a = f32::from(s[3]) / 255.0;
        acc[0] += f32::from(s[0]) * a;
        acc[1] += f32::from(s[1]) * a;
        acc[2] += f32::from(s[2]) * a;
        acc[3] += f32::from(s[3]);
    }
    let out_a = acc[3] * 0.25;
    if out_a <= 0.5 {
        return [0, 0, 0, 0];
    }
    let inv_a = 255.0 / acc[3];
    [
        (acc[0] * inv_a).round().clamp(0.0, 255.0) as u8,
        (acc[1] * inv_a).round().clamp(0.0, 255.0) as u8,
        (acc[2] * inv_a).round().clamp(0.0, 255.0) as u8,
        out_a.round().clamp(0.0, 255.0) as u8,
    ]
}

fn hash2(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32)
        .wrapping_mul(374_761_393)
        .wrapping_add((y as u32).wrapping_mul(668_265_263))
        .wrapping_add(seed.wrapping_mul(1_442_695_041));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 0x00ff_ffff) as f32 / 16_777_215.0
}

fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let fx = x - xi as f32;
    let fy = y - yi as f32;
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);
    let n00 = hash2(xi, yi, seed);
    let n10 = hash2(xi + 1, yi, seed);
    let n01 = hash2(xi, yi + 1, seed);
    let n11 = hash2(xi + 1, yi + 1, seed);
    let top = n00 + (n10 - n00) * sx;
    let bot = n01 + (n11 - n01) * sx;
    top + (bot - top) * sy
}

fn fbm(x: f32, y: f32, seed: u32) -> f32 {
    0.55 * value_noise(x, y, seed)
        + 0.30 * value_noise(x * 2.1, y * 2.1, seed ^ 0x9e37)
        + 0.15 * value_noise(x * 4.3, y * 4.3, seed ^ 0x51a7)
}

pub fn eval_camo_preset(preset: CamoPreset, x: f32, y: f32, seed: u32) -> [u8; 3] {
    match preset {
        CamoPreset::Splinter => {
            // Hard-edged angular Voronoi/diagonal bands
            let u = x * 0.8 + y * 0.55;
            let v = -x * 0.45 + y * 0.9;
            let cell = hash2(u.floor() as i32, v.floor() as i32, seed);
            if cell < 0.34 {
                [66, 78, 68]
            } else if cell < 0.68 {
                [112, 122, 114]
            } else {
                [46, 52, 54]
            }
        }
        CamoPreset::GermanThreeTone => {
            let n1 = fbm(x, y, seed);
            let n2 = fbm(x + 17.3, y - 9.1, seed ^ 0x1337);
            if n1 > 0.58 {
                [76, 86, 56] // Olivgrün
            } else if n2 > 0.60 {
                [108, 72, 52] // Rotbraun
            } else {
                [168, 152, 112] // Dunkelgelb
            }
        }
        CamoPreset::AmbushDots => {
            let base = eval_camo_preset(CamoPreset::GermanThreeTone, x, y, seed);
            let dot = value_noise(x * 7.5, y * 7.5, seed ^ 0xabcd);
            if dot > 0.86 {
                [188, 174, 130]
            } else if dot < 0.12 {
                [62, 70, 48]
            } else {
                base
            }
        }
        CamoPreset::WinterWhitewash => {
            let n = fbm(x * 1.4, y * 1.4, seed);
            if n > 0.35 {
                [218, 222, 224]
            } else {
                [84, 92, 82]
            }
        }
        CamoPreset::DigitalUrban => {
            let gx = (x * 8.0).floor() as i32;
            let gy = (y * 8.0).floor() as i32;
            let n =
                hash2(gx, gy, seed) * 0.45 + fbm(gx as f32 * 0.25, gy as f32 * 0.25, seed) * 0.55;
            if n < 0.35 {
                [56, 62, 68]
            } else if n < 0.65 {
                [124, 130, 136]
            } else {
                [184, 190, 194]
            }
        }
    }
}

/// Normalize a Dagor `.blk` `from` wildcard so matching `_c` and `_n` pairs share one slot key
/// while distinct sub-parts (e.g., `saab_ja37_interior_c*` vs `saab_ja37d_c*`) never collide.
fn mapping_pair_stem(from: &str) -> String {
    let s = from.trim_end_matches('*').to_ascii_lowercase();
    for suffix in ["_c_dmg", "_n_dmg", "_camo_c", "_c", "_n", "_a"] {
        if let Some(base) = s.strip_suffix(suffix) {
            return base.to_string();
        }
    }
    s
}

/// Returns `true` for FX, flame, propeller-blur, null-helper, or blended glass materials that
/// must be skipped in the opaque PBR viewport instead of rendered with solid paint textures.
fn is_hidden_fx_material(mat: &VehicleMaterialSlot) -> bool {
    let name = mat.name.to_ascii_lowercase();
    name.contains("dynamic_null")
        || name.contains("aces_weapon_fire")
        || name.contains("propeller_")
        || (mat.alpha == MaterialAlphaMode::Blend
            && (mat.color_key.is_none() || name.contains("glass")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_decal_camo_mask_and_wtskin_pixel_roundtrip() {
        // Fast 32x32 test verifying real painted color, tank camo-mask polarity (0=block camo),
        // and lossless `.wtskin` save/reload pixel preservation.
        let base_c =
            RgbaTexture::new(32, 32, vec![100, 100, 100, 255].repeat(32 * 32)).expect("base color");
        let mut slot = TextureSlot::from_base_textures(
            "body".into(),
            "Body".into(),
            VehiclePart::Body,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            Some("body_c.dds".into()),
            None,
        );

        let brush = BrushSettings {
            color: [255, 0, 0],
            radius_uv: 0.25,
            hardness: 1.0,
            opacity: 1.0,
            paint_color: true,
            paint_camo_mask: true,
            camo_passthrough: 0,
            ..Default::default()
        };
        assert!(slot.paint_uv_dab(Vec2::new(0.5, 0.5), brush));
        let center = (16 * 32 + 16) * 4;
        assert_eq!(
            &slot.composited_albedo_rgba[center..center + 4],
            &[255, 0, 0, 0]
        );
        assert_eq!(&slot.composited_albedo_rgba[0..4], &[100, 100, 100, 255]);

        let mut proj = SkinProject::empty_preview();
        proj.slots = vec![slot];
        let tmp = std::env::temp_dir().join("wt_project_pixel_roundtrip.wtskin");
        proj.save_wtskin(&tmp).expect("save wtskin");
        let reloaded = SkinProject::load_wtskin(&tmp).expect("load wtskin");
        let _ = fs::remove_file(&tmp);
        assert_eq!(
            &reloaded.slots[0].composited_albedo_rgba[center..center + 4],
            &[255, 0, 0, 0]
        );
    }

    #[test]
    fn mapping_pair_stem_and_hidden_fx_material_rules() {
        assert_eq!(mapping_pair_stem("saab_ja37_camo_c*"), "saab_ja37");
        assert_eq!(mapping_pair_stem("saab_ja37_n*"), "saab_ja37");
        assert_eq!(mapping_pair_stem("saab_ja37_c_dmg*"), "saab_ja37");
        assert_eq!(mapping_pair_stem("saab_ja37_n_dmg*"), "saab_ja37");
        assert_eq!(mapping_pair_stem("saab_ja37d_c*"), "saab_ja37d");
        assert_eq!(mapping_pair_stem("saab_ja37d_n*"), "saab_ja37d");
        assert_eq!(
            mapping_pair_stem("saab_ja37_interior_c*"),
            "saab_ja37_interior"
        );
        assert_eq!(mapping_pair_stem("x_gauge_glass_c*"), "x_gauge_glass");
        assert_eq!(
            mapping_pair_stem("stug_40_ausf_g_addarmor_c*"),
            "stug_40_ausf_g_addarmor"
        );
        assert_eq!(
            mapping_pair_stem("stuh_iii_ausf_g_addarmor_c*"),
            "stuh_iii_ausf_g_addarmor"
        );

        let make_mat =
            |name: &str, alpha: MaterialAlphaMode, color_key: Option<&str>| VehicleMaterialSlot {
                index: 0,
                name: name.into(),
                part: VehiclePart::Airframe,
                color_key: color_key.map(str::to_string),
                pbr_key: None,
                double_sided: false,
                alpha,
                color_png: None,
                raw_color_png: None,
                raw_normal_png: None,
                normal_gl_png: None,
                metal_rough_png: None,
            };

        assert!(is_hidden_fx_material(&make_mat(
            "matR8_aces_weapon_fire",
            MaterialAlphaMode::Blend,
            Some("jet_flame_diamonds")
        )));
        assert!(is_hidden_fx_material(&make_mat(
            "matR16_dynamic_null",
            MaterialAlphaMode::Opaque,
            None
        )));
        assert!(is_hidden_fx_material(&make_mat(
            "matR1_dynamic_glass_chrome",
            MaterialAlphaMode::Blend,
            None
        )));
        assert!(is_hidden_fx_material(&make_mat(
            "matR14_propeller_front",
            MaterialAlphaMode::Opaque,
            Some("multi_blade_slow_propmask")
        )));
        assert!(!is_hidden_fx_material(&make_mat(
            "matR0_dynamic_masked_chrome_bump",
            MaterialAlphaMode::Opaque,
            Some("saab_ja37di_c")
        )));

        // End-to-end check against real local samples if present
        let skin_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples/skins/ja37di");
        let wtveh_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../samples/models/saab_ja37di.wtveh");
        if skin_dir.is_dir() && wtveh_path.is_file() {
            let mut proj = SkinProject::open_skin_folder(&skin_dir).expect("open ja37di");
            assert_eq!(proj.vehicle_kind, SkinVehicleKind::Aircraft);
            assert!(!proj.camo_preview.enabled);
            let active = &proj.slots[proj.active_slot];
            assert_eq!((active.width, active.height), (4096, 4096));
            assert_eq!(active.color_filename.as_deref(), Some("saab_ja37d_c.dds"));

            proj.attach_vehicle_pack(&wtveh_path)
                .expect("attach saab_ja37di.wtveh");
            assert_eq!(proj.vehicle_kind, SkinVehicleKind::Aircraft);
            assert!(!proj.camo_preview.enabled);
            assert_eq!(proj.material_to_slot[8], None); // jet_flame_diamonds FX
            assert_eq!(proj.material_to_slot[16], None); // dynamic_null
            assert_eq!(proj.material_to_slot[0], Some(proj.active_slot)); // airframe
            assert_eq!(proj.material_to_slot[17], Some(proj.active_slot)); // skinned airframe
            assert_eq!(proj.slots[proj.material_to_slot[0].unwrap()].width, 4096);
            // Weapon pods must NOT bind to the airframe slot
            assert_ne!(proj.material_to_slot[10], Some(proj.active_slot));
        }
    }

    #[test]
    fn maus_stock_wtveh_deduplicates_selfillum_body_and_excludes_accessories() {
        let wtveh_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../samples/models/pzkpfw_VIII_maus.wtveh");
        if !wtveh_path.is_file() {
            return;
        }
        let mut proj = SkinProject::empty_preview();
        proj.attach_vehicle_pack(&wtveh_path)
            .expect("attach pzkpfw_VIII_maus.wtveh");
        assert_eq!(proj.vehicle_kind, SkinVehicleKind::Tank);
        assert!(proj.camo_preview.enabled);

        let primary: Vec<_> = proj
            .slots
            .iter()
            .filter(|s| !s.is_stock_accessory)
            .collect();
        assert_eq!(
            primary.len(),
            3,
            "expected exactly Body, Turret, Gun primary slots; got {:?}",
            primary
                .iter()
                .map(|s| (&s.label, &s.color_filename))
                .collect::<Vec<_>>()
        );
        // mat[0] (body), mat[2] (body selfillum nocamo), mat[11] (skinned body) must ALL share one slot!
        assert_eq!(proj.material_to_slot[0], proj.material_to_slot[2]);
        assert_eq!(proj.material_to_slot[0], proj.material_to_slot[11]);

        // Verify `.wtveh` symmetry mirrors left/right across Z=0 (not front/back X=0)
        let (mp, mn) = proj.mirror_point_and_normal(Vec3::new(1.5, 2.5, 1.2), Vec3::Z);
        assert!((mp - Vec3::new(1.5, 2.5, -1.2)).length() < 1e-5);
        assert!((mn - Vec3::NEG_Z).length() < 1e-5);
    }

    #[test]
    fn dirty_rect_recomposite_matches_full_recomposite() {
        let base_c =
            RgbaTexture::new(128, 128, vec![90, 100, 95, 255].repeat(128 * 128)).expect("base");
        let mut slot = TextureSlot::from_base_textures(
            "t".into(),
            "Test".into(),
            VehiclePart::Body,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            None,
            None,
        );
        let init_rev = slot.revision;
        let init_nrm_rev = slot.normal_revision;
        let brush = BrushSettings {
            radius_uv: 0.06,
            hardness: 0.65,
            opacity: 0.9,
            paint_color: true,
            color: [220, 40, 30],
            paint_roughness: true,
            roughness: 80,
            paint_metallic: true,
            metallic: 190,
            paint_camo_mask: true,
            camo_passthrough: 0,
            symmetry_x: false,
        };
        assert!(slot.paint_uv_line(Vec2::new(0.2, 0.3), Vec2::new(0.35, 0.4), brush, false));
        assert_eq!(
            slot.normal_revision, init_nrm_rev,
            "brush paint must not bump normal_revision"
        );
        let dirty = slot
            .dirty_rect_since(init_rev)
            .expect("dirty rect must be recorded");
        assert!(!dirty.is_empty());

        let partial_albedo = slot.composited_albedo_rgba.clone();
        let partial_mr = slot.composited_mr_rgba.clone();

        slot.recomposite();
        assert_eq!(partial_albedo, slot.composited_albedo_rgba);
        assert_eq!(partial_mr, slot.composited_mr_rgba);
        assert!(
            slot.dirty_rect_since(init_rev).is_none(),
            "full recomposite clears dirty history"
        );
    }

    #[test]
    fn thin_3d_line_preserves_exact_requested_thickness() {
        let mut proj = SkinProject::empty_preview();
        let req_thick = 0.004f32;
        let slots = proj
            .project_line_3d(
                (0, Vec3::new(-1.0, 0.5, 1.0), Vec3::Z),
                (0, Vec3::new(1.0, 0.5, 1.0), Vec3::Z),
                req_thick,
                [220, 40, 30, 255],
                [0, 0, 0, 0],
                0.0,
                true,
                false,
                false,
            )
            .expect("projected thin 3D line");
        let slot = &proj.slots[slots[0]];
        let layer = slot.layers.last().expect("line layer");
        let SkinLayerKind::ProjectedDecal3D { size_m, image, .. } = &layer.kind else {
            panic!("expected ProjectedDecal3D");
        };
        // Visible stroke height excludes the 8px top + 8px bottom transparent padding.
        let stroke_frac = (image.height as f32 - 16.0) / image.height.max(1) as f32;
        let visible_thick_m = size_m[1] * stroke_frac;
        assert!(
            (visible_thick_m - req_thick).abs() < 0.001,
            "expected visible thickness ~{req_thick}m, got {visible_thick_m}m (size_m={size_m:?})"
        );
    }

    #[test]
    fn export_aircraft_with_damage_enabled_writes_dmg_textures_and_blk_entries() {
        let base_c =
            RgbaTexture::new(64, 64, vec![200, 205, 210, 255].repeat(64 * 64)).expect("base");
        let mut slot = TextureSlot::from_base_textures(
            "saab_ja37di".into(),
            "Airframe".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            Some("saab_ja37di_c.dds".into()),
            Some("saab_ja37di_n.dds".into()),
        );
        slot.damage_settings = DamageSettings {
            enabled: true,
            intensity: 0.85,
            scorch: 0.7,
            hole_density: 0.75,
            seed: 7,
        };
        let mut proj = SkinProject::empty_preview();
        proj.title = "dmg_export_test".into();
        proj.slots = vec![slot];
        proj.variants = vec![VariantTarget {
            variant_id: "saab_ja37di".into(),
            skin_name: "user".into(),
            mappings: vec![
                TextureMapping::new(
                    MappingKind::ReplaceTex,
                    "saab_ja37di_c*".into(),
                    "saab_ja37di_c.dds".into(),
                    None,
                ),
                TextureMapping::new(
                    MappingKind::ReplaceTex,
                    "saab_ja37di_n*".into(),
                    "saab_ja37di_n.dds".into(),
                    None,
                ),
            ],
        }];

        let out_dir =
            std::env::temp_dir().join(format!("rivetline_dmg_export_{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_dir);
        let written = proj
            .export_to_userskins(
                &out_dir,
                ExportOptions {
                    format: wt_dds::ExportFormat::Png32,
                    ..Default::default()
                },
            )
            .expect("export with dmg");

        let names: Vec<String> = written
            .iter()
            .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
            .collect();
        assert!(names.contains(&"saab_ja37di_c.png".to_string()));
        assert!(names.contains(&"saab_ja37di_n.png".to_string()));
        assert!(names.contains(&"saab_ja37di_c_dmg.png".to_string()));
        assert!(names.contains(&"saab_ja37di_n_dmg.png".to_string()));
        assert!(names.contains(&"saab_ja37di.blk".to_string()));

        let blk = fs::read_to_string(out_dir.join("saab_ja37di.blk")).expect("read blk");
        assert!(blk.contains("saab_ja37di_c_dmg*"));
        assert!(blk.contains("saab_ja37di_c_dmg.png"));
        assert!(blk.contains("saab_ja37di_n_dmg*"));
        assert!(blk.contains("saab_ja37di_n_dmg.png"));
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn external_rgba_roundtrip_updates_paint_layer_and_resizes() {
        let base_c =
            RgbaTexture::new(64, 64, vec![100, 100, 100, 255].repeat(64 * 64)).expect("base");
        let mut slot = TextureSlot::from_base_textures(
            "airframe".into(),
            "Airframe".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            Some("plane_c.dds".into()),
            Some("plane_n.dds".into()),
        );
        let exact =
            RgbaTexture::new(64, 64, vec![10, 200, 40, 255].repeat(64 * 64)).expect("exact");
        let idx1 = slot.apply_external_rgba("External Edit (Live)", &exact);
        assert_eq!(slot.active_layer, Some(idx1));
        assert_eq!(&slot.composited_albedo_rgba[0..4], &[10, 200, 40, 0]);
        let count_after_first = slot.layers.len();

        // Resized update must reuse the same named layer idempotently.
        let resized = RgbaTexture::new(32, 32, vec![220, 50, 30, 255].repeat(32 * 32)).expect("32");
        let idx2 = slot.apply_external_rgba("External Edit (Live)", &resized);
        assert_eq!(idx2, idx1);
        assert_eq!(slot.layers.len(), count_after_first);
        assert_eq!(slot.composited_albedo_rgba[0], 220);
        assert_eq!(slot.composited_albedo_rgba[1], 50);
        assert_eq!(slot.composited_albedo_rgba[2], 30);
    }

    #[test]
    fn paint_pixel_line_draws_exact_1px_bresenham_pixels() {
        let base_c =
            RgbaTexture::new(32, 32, vec![100, 100, 100, 255].repeat(32 * 32)).expect("base");
        let mut slot = TextureSlot::from_base_textures(
            "px".into(),
            "Pixel".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            None,
            None,
        );
        let brush = BrushSettings {
            opacity: 1.0,
            paint_color: true,
            color: [255, 0, 0],
            paint_roughness: false,
            paint_metallic: false,
            paint_camo_mask: false,
            ..Default::default()
        };
        assert!(slot.paint_pixel_line([4, 4], [8, 8], 1, brush, false));
        for i in 4..=8 {
            let off = (i * 32 + i) * 4;
            assert_eq!(&slot.composited_albedo_rgba[off..off + 3], &[255, 0, 0]);
        }
        // Adjacent off-diagonal pixel must stay untouched (zero AA bleed).
        let adj = (4 * 32 + 5) * 4;
        assert_eq!(&slot.composited_albedo_rgba[adj..adj + 3], &[100, 100, 100]);

        // Erase single pixel back to base color.
        assert!(slot.paint_pixel_line([6, 6], [6, 6], 1, brush, true));
        let mid = (6 * 32 + 6) * 4;
        assert_eq!(&slot.composited_albedo_rgba[mid..mid + 3], &[100, 100, 100]);
        // Neighbor on line stays painted.
        let keep = (5 * 32 + 5) * 4;
        assert_eq!(&slot.composited_albedo_rgba[keep..keep + 3], &[255, 0, 0]);
    }

    #[test]
    fn mirror_uv_3d_finds_opposite_side_on_preview_mesh() {
        let mut proj = SkinProject::empty_preview();
        let ray = Ray {
            origin: Vec3::new(3.0, 0.5, 0.0),
            dir: Vec3::NEG_X,
        };
        let (slot_idx, _, _, hit_uv) = proj.pick_3d(ray).expect("hit preview mesh");
        let mirrored = proj.mirror_uv_3d(slot_idx, hit_uv);
        assert!(mirrored.is_some(), "expected opposite-side UV mirror hit");
        let (m_slot, m_uv) = mirrored.unwrap();
        assert_eq!(m_slot, slot_idx);
        assert!(
            m_uv.distance(hit_uv) > 0.01,
            "mirrored UV should map to opposite side (hit={hit_uv:?}, mirror={m_uv:?})"
        );
    }
}
