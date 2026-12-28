//! Bridge between War Thunder's Dagor Engine vehicle files (`patodois/wt-unpack`),
//! portable cross-machine `.wtveh` vehicle packs, `wt-blk` skin mappings, and
//! `texturecraft-geom` 3D meshes.
//!
//! Workflow:
//! - On a machine with War Thunder installed (e.g. Windows): call [`discover_vehicles`] and
//!   [`pack_vehicle_from_wt`] (or the `rivetline-cli pack-vehicle` command) to extract
//!   any tank or aircraft into a self-contained `.wtveh` pack.
//! - On any machine (including macOS without a WT install): call [`VehiclePack::load`] to
//!   hydrate the full 3D mesh, material slot bindings, and stock factory `_c` / `_n` textures.

pub mod catalog;
pub mod external;
pub use catalog::{
    VehicleCatalogEntry, VehicleCategory, VehicleCountry, VehiclePreview, build_vehicle_catalog,
    infer_country_from_name, parse_steam_library_vdf, parse_units_csv, render_vehicle_preview,
    render_vehicle_preview_multi,
};
pub use external::{ExternalMaterial, ExternalModel, load_external_mesh};

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use glam::{Vec2, Vec3};
use image::{ImageFormat, RgbaImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use texturecraft_geom::{Mesh as TcMesh, SubMesh as TcSubMesh};
use wt_blk::{
    SkinFolder, SkinVehicleKind, TextureMapping, TextureRole, VehiclePart, infer_vehicle_part,
};
use wt_dds::RgbaTexture;
use wt_formats::grp::{GrpPack, class_id};
use wt_unpack::texlib::TextureLibrary;
use wt_unpack::vehicle::{self, Alpha};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Entry discovered inside a local War Thunder installation's `.grp` archives.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredVehicle {
    /// Dagor `DynModel` resource name (e.g., `saab_jas39c`, `germ_leopard_2a6`).
    pub model_name: String,
    /// Path to the `.grp` pack containing this model (and its `_skeleton`).
    pub grp_path: PathBuf,
    /// Broad category inferred from pack path / model naming conventions.
    pub vehicle_kind: SkinVehicleKind,
}

/// Auto-detect War Thunder installation directories on Windows and macOS.
/// On Windows, queries Steam & Gaijin registry keys, parses `libraryfolders.vdf` (prioritizing
/// War Thunder app ID `236390`), and scans all available drive letters.
pub fn detect_war_thunder_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let query_reg = |key: &str, value: &str| -> Option<String> {
            let output = std::process::Command::new("reg")
                .args(["query", key, "/v", value])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                if let Some(idx) = line.find("REG_SZ") {
                    let val = line[idx + 6..].trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
            None
        };

        // 1. Check Gaijin launcher registry keys
        for (key, val) in [
            (r"HKCU\Software\Gaijin\WarThunder", "InstallLocation"),
            (r"HKCU\Software\Gaijin\WarThunder", "Path"),
            (
                r"HKLM\SOFTWARE\WOW6432Node\Gaijin\WarThunder",
                "InstallLocation",
            ),
        ] {
            if let Some(p) = query_reg(key, val) {
                candidates.push(PathBuf::from(p));
            }
        }

        // 2. Check Steam registry + libraryfolders.vdf (prioritizes app 236390)
        for (key, val) in [
            (r"HKCU\Software\Valve\Steam", "SteamPath"),
            (r"HKLM\SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
        ] {
            if let Some(steam_root) = query_reg(key, val) {
                let sroot = PathBuf::from(steam_root.replace('/', "\\"));
                candidates.push(sroot.join(r"steamapps\common\War Thunder"));
                let vdf_path = sroot.join(r"steamapps\libraryfolders.vdf");
                if let Ok(vdf) = fs::read_to_string(&vdf_path) {
                    for lib in catalog::parse_steam_library_vdf(&vdf) {
                        candidates.push(lib.join(r"steamapps\common\War Thunder"));
                    }
                }
            }
        }

        // 3. Scan every existing drive letter for standard Steam / Gaijin / Epic installs
        for letter in b'A'..=b'Z' {
            let d = letter as char;
            let root = PathBuf::from(format!("{d}:\\"));
            if !root.is_dir() {
                continue;
            }
            candidates.push(root.join(r"Program Files (x86)\Steam\steamapps\common\War Thunder"));
            candidates.push(root.join(r"Program Files\Steam\steamapps\common\War Thunder"));
            candidates.push(root.join(r"SteamLibrary\steamapps\common\War Thunder"));
            candidates.push(root.join(r"Games\War Thunder"));
            candidates.push(root.join(r"WarThunder"));
            candidates.push(root.join(r"Program Files\Epic Games\WarThunder"));
        }

        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local_app_data).join("WarThunder"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            candidates.push(
                h.join("Library/Application Support/Steam/steamapps/common/War Thunder/WarThunderLauncher.app/Contents/WarThunder.app/Contents/Resources/game"),
            );
            candidates
                .push(h.join("Library/Application Support/Steam/steamapps/common/War Thunder"));
        }
        candidates.push(PathBuf::from(
            "/Applications/WarThunderLauncher.app/Contents/WarThunder.app/Contents/Resources/game",
        ));
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            candidates.push(h.join(".local/share/Steam/steamapps/common/War Thunder"));
            candidates.push(h.join(".steam/steam/steamapps/common/War Thunder"));
        }
    }

    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter(|p| p.join("content").is_dir() || p.join("res").is_dir())
        .filter(|p| {
            let key = p
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            seen.insert(key)
        })
        .collect()
}

/// Scan a War Thunder installation directory for extractable vehicle `DynModel` assets inside `.grp` packs.
///
/// Only models that also have a matching `<name>_skeleton` resource in the same `.grp` pack are returned,
/// and optional `filter` performs a case-insensitive substring match on the model name.
pub fn discover_vehicles(game_dir: &Path, filter: Option<&str>) -> Result<Vec<DiscoveredVehicle>> {
    let mut grp_files = Vec::new();
    for sub in ["content", "res"] {
        let root = game_dir.join(sub);
        if root.is_dir() {
            collect_grp_files(&root, &mut grp_files);
        }
    }
    grp_files.sort();

    let filter_lower = filter.map(str::to_ascii_lowercase);
    let mut found: Vec<DiscoveredVehicle> = grp_files
        .par_iter()
        .flat_map(|grp_path| {
            let path_lower = grp_path
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            if !looks_like_vehicle_pack(&path_lower) {
                return Vec::new();
            }
            let Ok(mapped) = vehicle::map(grp_path) else {
                return Vec::new();
            };
            let Ok(pack) = GrpPack::parse(&mapped) else {
                return Vec::new();
            };
            let pack_kind = infer_kind_from_pack_name(&path_lower);
            let mut local = Vec::new();
            for res in &pack.resources {
                if res.class_id != class_id::DYN_MODEL {
                    continue;
                }
                if is_excluded_model_name(&res.name) {
                    continue;
                }
                if let Some(ref f) = filter_lower
                    && !res.name.to_ascii_lowercase().contains(f)
                {
                    continue;
                }
                let skel_name = format!("{}_skeleton", res.name);
                if pack.find(&skel_name, class_id::GEOM_NODE_TREE).is_none() {
                    continue;
                }
                local.push(DiscoveredVehicle {
                    model_name: res.name.clone(),
                    grp_path: grp_path.clone(),
                    vehicle_kind: pack_kind,
                });
            }
            local
        })
        .collect();

    found.sort_by(|a, b| {
        a.model_name
            .to_ascii_lowercase()
            .cmp(&b.model_name.to_ascii_lowercase())
    });
    found.dedup_by(|a, b| a.model_name.eq_ignore_ascii_case(&b.model_name));
    Ok(found)
}

/// Returns `true` for internal/cutaway/damage/ordnance `DynModel` resources that should never
/// appear as selectable skinnable vehicles in the Model Explorer.
pub fn is_excluded_model_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if low.ends_with("_xray")
        || low.contains("_xray_")
        || low.ends_with("_dmg")
        || low.ends_with("_dm")
        || low.contains("_cockpit")
        || low.ends_with("_expl")
        || low.ends_with("_wreck")
        || low.ends_with("_crash")
        || low.ends_with("_dead")
        || low.ends_with("_destroyed")
        || low.ends_with("_deform")
        || low.ends_with("_destr")
        || low.ends_with("_collision")
        || low.ends_with("_skel")
    {
        return true;
    }
    if low.contains("_smoke_barrel")
        || low.contains("_cartridge_case")
        || low.contains("_rocket")
        || low.contains("_missile")
    {
        return true;
    }
    const EXCLUDED_PREFIXES: &[&str] = &[
        "tank_shell_",
        "tank_sabot_",
        "plane_shell_",
        "grenade_",
        "torpedo_",
        "depth_charge_",
        "mine_",
        "bomb_",
        "ac_",
        "ct_",
        "cartridge_case",
    ];
    EXCLUDED_PREFIXES.iter().any(|pfx| low.starts_with(pfx))
}

fn collect_grp_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_grp_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("grp") {
            out.push(p);
        }
    }
}

fn looks_like_vehicle_pack(path_lower: &str) -> bool {
    let fname = path_lower.rsplit('/').next().unwrap_or(path_lower);
    if path_lower.contains("/pkg_infantry/")
        || path_lower.contains("/pkg_cockpits/")
        || fname == "units.grp"
        || fname == "air.grp"
        || fname.contains("_xray")
        || fname.contains("_logic")
        || fname.contains("_weaponry")
        || fname.contains("_towed")
        || fname.contains("railway_vehicles")
        || fname.contains("_train_")
        || fname.contains("_wagon")
        || fname.contains("sleeping_car")
        || fname.contains("panzerzug")
        || fname.contains("caterpillar_d7")
        || fname.contains("damaged_ri")
        || fname.contains("vehicles_ri")
        || fname.contains("oil_tank")
        || fname.contains("tankers")
        || fname.contains("gm_lvl_assets")
    {
        return false;
    }

    path_lower.contains("/aircrafts/")
        || path_lower.contains("/tanks/")
        || path_lower.contains("/helicopters/")
        || path_lower.contains("/ships/")
        || fname.contains("aircraft")
        || fname.contains("tanks")
        || fname.contains("gm_")
        || fname.contains("units")
        || fname.contains("vehicles")
        || fname.contains("planes")
        || fname.contains("helicopters")
}

fn infer_kind_from_pack_name(path_lower: &str) -> SkinVehicleKind {
    if path_lower.contains("/tanks/") || path_lower.contains("tank") || path_lower.contains("gm_") {
        SkinVehicleKind::Tank
    } else if path_lower.contains("/aircrafts/")
        || path_lower.contains("/helicopters/")
        || path_lower.contains("aircraft")
        || path_lower.contains("plane")
        || path_lower.contains("helicopter")
    {
        SkinVehicleKind::Aircraft
    } else {
        SkinVehicleKind::Unknown
    }
}

/// Alpha mode serialized in a `.wtveh` manifest.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum MaterialAlphaMode {
    Opaque,
    Mask(f32),
    Blend,
}

impl From<Alpha> for MaterialAlphaMode {
    fn from(a: Alpha) -> Self {
        match a {
            Alpha::Opaque => Self::Opaque,
            Alpha::Mask(c) => Self::Mask(c),
            Alpha::Blend => Self::Blend,
        }
    }
}

/// Material slot metadata saved inside a portable `.wtveh` pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VehicleMaterialSlot {
    pub index: usize,
    pub name: String,
    pub part: VehiclePart,
    /// Dagor color texture stem (matches `.blk` `from:t="<key>*"`).
    pub color_key: Option<String>,
    /// Dagor packed normal texture stem (matches `.blk` `from:t="<key>*"`).
    pub pbr_key: Option<String>,
    pub double_sided: bool,
    pub alpha: MaterialAlphaMode,
    /// Relative path inside the `.wtveh` archive for baked stock preview albedo PNG.
    pub color_png: Option<String>,
    /// Relative path inside the `.wtveh` archive for stock raw `_c` RGBA PNG (preserves tank camo mask alpha!).
    pub raw_color_png: Option<String>,
    /// Relative path inside the `.wtveh` archive for stock raw Dagor `_n` RGBA PNG (preserves factory rivets & panel lines!).
    pub raw_normal_png: Option<String>,
    /// Relative path inside the `.wtveh` archive for unpacked OpenGL normal PNG.
    pub normal_gl_png: Option<String>,
    /// Relative path inside the `.wtveh` archive for unpacked glTF metallic-roughness PNG.
    pub metal_rough_png: Option<String>,
}

/// Skeleton node metadata in a `.wtveh` pack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VehicleNode {
    pub name: String,
    pub parent: Option<usize>,
    pub pivot: [f32; 3],
}

/// Contiguous sub-mesh slice inside `geometry.bin`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubMeshRecord {
    pub name: String,
    pub material: usize,
    pub node: usize,
    pub skinned: bool,
    pub index_start: u32,
    pub index_count: u32,
}

/// Top-level JSON manifest stored as `manifest.json` inside a `.wtveh` archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VehicleManifest {
    pub schema_version: u32,
    pub model_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub component_models: Vec<String>,
    pub vehicle_kind: SkinVehicleKind,
    pub vertex_count: u32,
    pub index_count: u32,
    pub materials: Vec<VehicleMaterialSlot>,
    pub nodes: Vec<VehicleNode>,
    pub submeshes: Vec<SubMeshRecord>,
}

/// Loaded portable `.wtveh` vehicle pack ready for 3D rendering, baking, and painting.
#[derive(Debug, Clone)]
pub struct VehiclePack {
    pub manifest: VehicleManifest,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// Decoded stock textures keyed by their archive path (e.g. `textures/mat0_raw_n.png`).
    pub textures: BTreeMap<String, RgbaTexture>,
}

/// Binding between a `.wtveh` vehicle material slot and a WT Live `.blk` texture mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotBinding {
    pub material_index: usize,
    pub material_name: String,
    pub part: VehiclePart,
    pub color_override: Option<TextureMapping>,
    pub normal_override: Option<TextureMapping>,
}

/// Read only `manifest.json` from an existing `.wtveh` archive without decoding geometry or textures.
pub fn read_wtveh_manifest(path: &Path) -> Result<VehicleManifest> {
    let file = File::open(path)
        .with_context(|| format!("opening `.wtveh` archive at {}", path.display()))?;
    let mut archive = ZipArchive::new(BufReader::new(file))?;
    let f = archive.by_name("manifest.json")?;
    Ok(serde_json::from_reader(f)?)
}

/// Extract a vehicle directly from a local War Thunder install into a portable `.wtveh` pack.
///
/// This is designed to be run on a machine with War Thunder installed (e.g. Windows) and produces
/// a single self-contained `.wtveh` file that can be opened on macOS or Windows with zero game files.
pub fn pack_vehicle_from_wt(
    game_dir: &Path,
    grp_path: &Path,
    model_name: &str,
    lod: usize,
    out_path: &Path,
) -> Result<VehicleManifest> {
    pack_vehicle_models_from_wt(
        game_dir,
        grp_path,
        model_name,
        &[model_name.to_string()],
        lod,
        out_path,
    )
}

/// Extract one or more companion `DynModel`s from the same `.grp` pack and merge them into a
/// single combined portable `.wtveh` archive (e.g. Churchill Crocodile + towed fuel trailer).
pub fn pack_vehicle_models_from_wt(
    game_dir: &Path,
    grp_path: &Path,
    primary_model_name: &str,
    model_names: &[String],
    lod: usize,
    out_path: &Path,
) -> Result<VehicleManifest> {
    let fallback_single = [primary_model_name.to_string()];
    let names = if model_names.is_empty() {
        &fallback_single[..]
    } else {
        model_names
    };

    let tex_index = Arc::new(vehicle::texture_index(game_dir)?);
    let lib = vehicle::Library::with_index(game_dir, Arc::clone(&tex_index))?;
    let texlib = TextureLibrary::from_index(tex_index);

    type MatKey = (String, Option<String>, Option<String>, bool, u8, u32);
    let alpha_key = |a: Alpha| -> (u8, u32) {
        match a {
            Alpha::Opaque => (0, 0),
            Alpha::Mask(c) => (1, c.to_bits()),
            Alpha::Blend => (2, 0),
        }
    };

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut submeshes: Vec<SubMeshRecord> = Vec::new();
    let mut nodes: Vec<VehicleNode> = Vec::new();
    let mut merged_materials = Vec::new();
    let mut mat_dedup: BTreeMap<MatKey, usize> = BTreeMap::new();

    for (model_idx, mname) in names.iter().enumerate() {
        let veh = lib
            .load(grp_path, mname, lod)
            .with_context(|| format!("loading `{mname}` from {}", grp_path.display()))?;

        let mut mat_remap = Vec::with_capacity(veh.materials.len());
        for mat in veh.materials {
            let (ad, ac) = alpha_key(mat.alpha);
            let key: MatKey = (
                mat.name.clone(),
                mat.color_key.clone(),
                mat.pbr_key.clone(),
                mat.double_sided,
                ad,
                ac,
            );
            let idx = if let Some(&existing) = mat_dedup.get(&key) {
                existing
            } else {
                let next = merged_materials.len();
                merged_materials.push(mat);
                mat_dedup.insert(key, next);
                next
            };
            mat_remap.push(idx);
        }

        let base_node = nodes.len();
        for n in &veh.nodes {
            let node_name = if model_idx > 0 {
                format!("{mname}/{}", n.name)
            } else {
                n.name.clone()
            };
            nodes.push(VehicleNode {
                name: node_name,
                parent: n.parent.map(|p| p + base_node),
                pivot: n.pivot,
            });
        }

        for mesh in &veh.meshes {
            if mesh.indices.is_empty() || mesh.positions.is_empty() {
                continue;
            }
            let base_vertex = positions.len() as u32;
            let index_start = indices.len() as u32;

            positions.extend_from_slice(&mesh.positions);
            if mesh.normals.len() == mesh.positions.len() {
                normals.extend_from_slice(&mesh.normals);
            } else {
                normals.extend(std::iter::repeat_n([0.0, 1.0, 0.0], mesh.positions.len()));
            }
            if mesh.uvs.len() == mesh.positions.len() {
                uvs.extend_from_slice(&mesh.uvs);
            } else {
                uvs.extend(std::iter::repeat_n([0.0, 0.0], mesh.positions.len()));
            }
            for &idx in &mesh.indices {
                indices.push(base_vertex + idx);
            }

            let raw_node_name = veh
                .nodes
                .get(mesh.node)
                .map(|n| n.name.as_str())
                .filter(|s| !s.is_empty());
            let node_name = match (model_idx > 0, raw_node_name) {
                (true, Some(rn)) => format!("{mname}/{rn}"),
                (true, None) => format!("{mname}/part_{}", submeshes.len()),
                (false, Some(rn)) => rn.to_string(),
                (false, None) => format!("part_{}", submeshes.len()),
            };

            let mapped_mat = mat_remap.get(mesh.material).copied().unwrap_or(0);
            submeshes.push(SubMeshRecord {
                name: node_name,
                material: mapped_mat,
                node: base_node + mesh.node,
                skinned: mesh.skinned,
                index_start,
                index_count: mesh.indices.len() as u32,
            });
        }
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file = File::create(out_path)
        .with_context(|| format!("creating `.wtveh` archive at {}", out_path.display()))?;
    let mut zip = ZipWriter::new(BufWriter::new(file));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut material_slots = Vec::with_capacity(merged_materials.len());
    for (idx, mat) in merged_materials.iter().enumerate() {
        let color_png = if let Some(img) = &mat.color {
            let rel = format!("textures/mat{idx}_color.png");
            write_png_to_zip(&mut zip, &rel, img.width, img.height, &img.rgba, opts)?;
            Some(rel)
        } else {
            None
        };

        let normal_gl_png = if let Some(img) = &mat.normal {
            let rel = format!("textures/mat{idx}_normal_gl.png");
            write_png_to_zip(&mut zip, &rel, img.width, img.height, &img.rgba, opts)?;
            Some(rel)
        } else {
            None
        };

        let metal_rough_png = if let Some(img) = &mat.metal_rough {
            let rel = format!("textures/mat{idx}_metal_rough.png");
            write_png_to_zip(&mut zip, &rel, img.width, img.height, &img.rgba, opts)?;
            Some(rel)
        } else {
            None
        };

        // Also capture raw unbaked stock `_c` and raw Dagor `_n` from `.dxp.bin` when present
        let raw_color_png = if let Some(key) = &mat.color_key {
            let base_key = key.split('+').next().unwrap_or(key);
            if let Ok(Some(raw)) = texlib.decode(base_key, u32::MAX) {
                let rel = format!("textures/mat{idx}_raw_c.png");
                write_png_to_zip(&mut zip, &rel, raw.width, raw.height, &raw.rgba, opts)?;
                Some(rel)
            } else {
                None
            }
        } else {
            None
        };

        let raw_normal_png = if let Some(key) = &mat.pbr_key {
            if let Ok(Some(raw)) = texlib.decode(key, u32::MAX) {
                let rel = format!("textures/mat{idx}_raw_n.png");
                write_png_to_zip(&mut zip, &rel, raw.width, raw.height, &raw.rgba, opts)?;
                Some(rel)
            } else {
                None
            }
        } else {
            None
        };

        let hint = mat.color_key.as_deref().unwrap_or(mat.name.as_str());
        let part = infer_vehicle_part(hint, TextureRole::AlbedoColor);

        material_slots.push(VehicleMaterialSlot {
            index: idx,
            name: mat.name.clone(),
            part,
            color_key: mat.color_key.clone(),
            pbr_key: mat.pbr_key.clone(),
            double_sided: mat.double_sided,
            alpha: mat.alpha.into(),
            color_png,
            raw_color_png,
            raw_normal_png,
            normal_gl_png,
            metal_rough_png,
        });
    }

    let vehicle_kind = if material_slots.iter().any(|m| {
        matches!(
            m.part,
            VehiclePart::Body | VehiclePart::Turret | VehiclePart::Gun | VehiclePart::Tracks
        )
    }) {
        SkinVehicleKind::Tank
    } else {
        let pack_fname = grp_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let inferred = infer_kind_from_pack_name(&pack_fname);
        if inferred != SkinVehicleKind::Unknown {
            inferred
        } else {
            SkinVehicleKind::Aircraft
        }
    };

    let component_models = if names.len() > 1 {
        names.to_vec()
    } else {
        Vec::new()
    };

    let manifest = VehicleManifest {
        schema_version: 1,
        model_name: primary_model_name.to_string(),
        component_models,
        vehicle_kind,
        vertex_count: positions.len() as u32,
        index_count: indices.len() as u32,
        materials: material_slots,
        nodes,
        submeshes,
    };

    // Write manifest.json
    zip.start_file("manifest.json", opts)?;
    serde_json::to_writer_pretty(&mut zip, &manifest)?;

    // Write compact little-endian geometry.bin
    zip.start_file("geometry.bin", opts)?;
    write_geometry_bin(&mut zip, &positions, &normals, &uvs, &indices)?;

    zip.finish()?;
    Ok(manifest)
}

fn write_png_to_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    rel_path: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
    opts: SimpleFileOptions,
) -> Result<()> {
    let img = RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| anyhow!("invalid RGBA buffer for `{rel_path}` ({width}x{height})"))?;
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)?;
    zip.start_file(rel_path, opts)?;
    zip.write_all(&buf.into_inner())?;
    Ok(())
}

fn write_geometry_bin<W: Write>(
    w: &mut W,
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Result<()> {
    w.write_all(b"WTVG")?;
    w.write_all(&1u32.to_le_bytes())?;
    w.write_all(&(positions.len() as u32).to_le_bytes())?;
    w.write_all(&(indices.len() as u32).to_le_bytes())?;
    for p in positions {
        for c in p {
            w.write_all(&c.to_le_bytes())?;
        }
    }
    for n in normals {
        for c in n {
            w.write_all(&c.to_le_bytes())?;
        }
    }
    for uv in uvs {
        for c in uv {
            w.write_all(&c.to_le_bytes())?;
        }
    }
    for &idx in indices {
        w.write_all(&idx.to_le_bytes())?;
    }
    Ok(())
}

fn read_geometry_bin<R: Read>(
    r: &mut R,
) -> Result<(Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u32>)> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    anyhow::ensure!(&magic == b"WTVG", "invalid geometry.bin magic");
    let mut hdr = [0u8; 12];
    r.read_exact(&mut hdr)?;
    let _version = u32::from_le_bytes(hdr[0..4].try_into()?);
    let v_count = u32::from_le_bytes(hdr[4..8].try_into()?) as usize;
    let i_count = u32::from_le_bytes(hdr[8..12].try_into()?) as usize;

    let read_f32s = |r: &mut R, count: usize| -> Result<Vec<f32>> {
        let mut raw = vec![0u8; count * 4];
        r.read_exact(&mut raw)?;
        Ok(raw
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect())
    };

    let pos_flat = read_f32s(r, v_count * 3)?;
    let nrm_flat = read_f32s(r, v_count * 3)?;
    let uv_flat = read_f32s(r, v_count * 2)?;

    let mut idx_raw = vec![0u8; i_count * 4];
    r.read_exact(&mut idx_raw)?;
    let indices: Vec<u32> = idx_raw
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();

    let positions = pos_flat
        .chunks_exact(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let normals = nrm_flat
        .chunks_exact(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let uvs = uv_flat.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
    Ok((positions, normals, uvs, indices))
}

impl VehiclePack {
    /// Load a portable `.wtveh` pack from disk (works on macOS & Windows without a WT install).
    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("opening `.wtveh` pack at {}", path.display()))?;
        let mut archive = ZipArchive::new(BufReader::new(file))?;

        let manifest: VehicleManifest = {
            let f = archive.by_name("manifest.json")?;
            serde_json::from_reader(f)?
        };

        let (positions, normals, uvs, indices) = {
            let mut f = archive.by_name("geometry.bin")?;
            read_geometry_bin(&mut f)?
        };

        let mut textures = BTreeMap::new();
        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx)?;
            let name = entry.name()?.into_owned();
            if name.starts_with("textures/") && name.ends_with(".png") {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                let img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)?.to_rgba8();
                textures.insert(name, RgbaTexture::from_rgba_image(img));
            }
        }

        Ok(Self {
            manifest,
            positions,
            normals,
            uvs,
            indices,
            textures,
        })
    }

    /// Convert this `.wtveh` pack into a validated `texturecraft_geom::Mesh` with MikkTSpace tangents.
    pub fn to_texturecraft_mesh(&self) -> Result<TcMesh> {
        let mut mesh = TcMesh {
            positions: self
                .positions
                .iter()
                .map(|&p| Vec3::from_array(p))
                .collect(),
            normals: self.normals.iter().map(|&n| Vec3::from_array(n)).collect(),
            tangents: Vec::new(),
            uvs: self.uvs.iter().map(|&uv| Vec2::from_array(uv)).collect(),
            extra_uvs: Vec::new(),
            colors: Vec::new(),
            indices: self.indices.clone(),
            submeshes: self
                .manifest
                .submeshes
                .iter()
                .map(|s| TcSubMesh {
                    name: s.name.clone(),
                    material: s.material,
                    start: s.index_start,
                    count: s.index_count,
                })
                .collect(),
            materials: self
                .manifest
                .materials
                .iter()
                .map(|m| m.name.clone())
                .collect(),
            diagonals: Vec::new(),
        };
        mesh.compute_tangents();
        mesh.validate().map_err(|e| {
            anyhow!(
                "invalid texturecraft mesh for `{}`: {e}",
                self.manifest.model_name
            )
        })?;
        Ok(mesh)
    }

    /// Match a War Thunder skin folder's `.blk` mappings to this vehicle's material slots.
    pub fn bind_skin_folder(&self, skin: &SkinFolder) -> Vec<SlotBinding> {
        let variant = skin
            .variants
            .iter()
            .find(|v| v.variant_id.eq_ignore_ascii_case(&self.manifest.model_name))
            .or_else(|| skin.variants.first());

        let Some(variant) = variant else {
            return Vec::new();
        };

        self.manifest
            .materials
            .iter()
            .map(|mat| {
                let color_stem = mat
                    .color_key
                    .as_deref()
                    .map(|k| k.split('+').next().unwrap_or(k).to_ascii_lowercase());
                let normal_stem = mat.pbr_key.as_deref().map(str::to_ascii_lowercase);

                let color_override = color_stem.as_ref().and_then(|stem| {
                    variant
                        .mappings
                        .iter()
                        .find(|m| {
                            m.role == TextureRole::AlbedoColor
                                && stem.starts_with(&m.from_stem().to_ascii_lowercase())
                        })
                        .cloned()
                });

                let normal_override = normal_stem.as_ref().and_then(|stem| {
                    variant
                        .mappings
                        .iter()
                        .find(|m| {
                            m.role == TextureRole::PackedNormal
                                && stem.starts_with(&m.from_stem().to_ascii_lowercase())
                        })
                        .cloned()
                });

                SlotBinding {
                    material_index: mat.index,
                    material_name: mat.name.clone(),
                    part: mat.part.clone(),
                    color_override,
                    normal_override,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_bin_roundtrip_and_texturecraft_mesh_build() {
        let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let normals = vec![[0.0, 0.0, 1.0]; 3];
        let uvs = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let indices = vec![0u32, 1, 2];

        let mut buf = Vec::new();
        write_geometry_bin(&mut buf, &positions, &normals, &uvs, &indices).expect("write");
        let (p2, n2, u2, i2) = read_geometry_bin(&mut Cursor::new(&buf)).expect("read");
        assert_eq!(positions, p2);
        assert_eq!(normals, n2);
        assert_eq!(uvs, u2);
        assert_eq!(indices, i2);

        let pack = VehiclePack {
            manifest: VehicleManifest {
                schema_version: 1,
                model_name: "test_tri".into(),
                component_models: Vec::new(),
                vehicle_kind: SkinVehicleKind::Aircraft,
                vertex_count: 3,
                index_count: 3,
                materials: vec![VehicleMaterialSlot {
                    index: 0,
                    name: "airframe".into(),
                    part: VehiclePart::Airframe,
                    color_key: Some("test_c".into()),
                    pbr_key: Some("test_n".into()),
                    double_sided: false,
                    alpha: MaterialAlphaMode::Opaque,
                    color_png: None,
                    raw_color_png: None,
                    raw_normal_png: None,
                    normal_gl_png: None,
                    metal_rough_png: None,
                }],
                nodes: vec![VehicleNode {
                    name: "root".into(),
                    parent: None,
                    pivot: [0.0; 3],
                }],
                submeshes: vec![SubMeshRecord {
                    name: "fuselage".into(),
                    material: 0,
                    node: 0,
                    skinned: false,
                    index_start: 0,
                    index_count: 3,
                }],
            },
            positions,
            normals,
            uvs,
            indices,
            textures: BTreeMap::new(),
        };

        let tc_mesh = pack
            .to_texturecraft_mesh()
            .expect("convert to texturecraft-geom");
        assert_eq!(tc_mesh.triangle_count(), 1);
        assert_eq!(tc_mesh.tangents.len(), 3);
    }

    #[test]
    fn vehicle_pack_path_filtering_and_kind_inference() {
        let included = [
            (
                "content/base/res/aircrafts/se_saab_j37.grp",
                SkinVehicleKind::Aircraft,
            ),
            (
                "content/base/res/aircrafts/ussr_su_25.grp",
                SkinVehicleKind::Aircraft,
            ),
            (
                "content/base/res/tanks/germ_pzkpfw_viii_maus.grp",
                SkinVehicleKind::Tank,
            ),
            (
                "content/base/res/tanks/germ_stug_40_ausf_g.grp",
                SkinVehicleKind::Tank,
            ),
        ];
        for (path, expected_kind) in included {
            assert!(
                looks_like_vehicle_pack(path),
                "expected `{path}` to be treated as a vehicle pack"
            );
            assert_eq!(
                infer_kind_from_pack_name(path),
                expected_kind,
                "unexpected kind for `{path}`"
            );
        }

        let excluded = [
            "content/base/res/aircrafts/aircraft_xray.grp",
            "content/base/res/aircrafts/aircraft_logic.grp",
            "content/base/res/aircrafts/air.grp",
            "content/base/res/units.grp",
            "content/base/res/ships/it_pships_weaponry.grp",
            "content/base/res/tanks/germ_towed.grp",
            "content/base/res/tanks/usa_railway_vehicles.grp",
            "content/base/res/tanks/germ_train_a.grp",
            "content/base/res/tanks/ussr_hopper_wagon.grp",
            "content/base/res/tanks/ussr_sleeping_car.grp",
            "content/base/res/tanks/germ_panzerzug_bp_44.grp",
            "content/base/res/tanks/ussr_caterpillar_d7.grp",
            "content/pkg_infantry/res/pkg_infantry_tanks.grp",
            "content/base/res/oil_tank.grp",
        ];
        for path in excluded {
            assert!(
                !looks_like_vehicle_pack(path),
                "expected `{path}` to be excluded"
            );
        }
    }

    #[test]
    fn excluded_model_name_filtering() {
        for bad in [
            "begleitpanzer_57_xray",
            "pzkpfw_VIII_maus_xray",
            "artillerie_turret_a_xray",
            "tank_xray_part",
            "leopard_2a7v_dmg",
            "bf_109_cockpit",
            "ba_10_expl",
            "tank_shell_ap",
            "9m114_rocket",
            "is_2m_kit_4rank_smoke_barrel",
            "torpedo_533mm_a184",
        ] {
            assert!(
                is_excluded_model_name(bad),
                "expected `{bad}` to be excluded"
            );
        }
        for good in [
            "begleitpanzer_57",
            "pzkpfw_VIII_maus",
            "a22f_mk_7_churchill_crocodile",
            "crocodile",
            "saab_ja37di",
            "flpz_IV_Wirbelwind",
            "mig_25pd",
        ] {
            assert!(
                !is_excluded_model_name(good),
                "expected `{good}` to be kept"
            );
        }
    }
}
