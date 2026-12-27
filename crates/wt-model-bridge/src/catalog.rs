//! War Thunder vehicle catalog (countries, categories, ranks, localized names) and
//! fast software 3D preview renderer for the in-app Model Explorer.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use wt_dds::RgbaTexture;
use wt_formats::{
    dynmodel::DynModel,
    geom_node_tree::GeomNodeTree,
    grp::{GrpPack, class_id},
};
use wt_unpack::{blk, vehicle, vromfs};

use crate::discover_vehicles;

/// Playable War Thunder nations for Explorer filtering and badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VehicleCountry {
    Usa,
    Germany,
    Ussr,
    Britain,
    Japan,
    China,
    Italy,
    France,
    Sweden,
    Israel,
    Other,
}

impl VehicleCountry {
    pub const ALL: [Self; 11] = [
        Self::Usa,
        Self::Germany,
        Self::Ussr,
        Self::Britain,
        Self::Japan,
        Self::China,
        Self::Italy,
        Self::France,
        Self::Sweden,
        Self::Israel,
        Self::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Usa => "USA",
            Self::Germany => "Germany",
            Self::Ussr => "USSR",
            Self::Britain => "Great Britain",
            Self::Japan => "Japan",
            Self::China => "China",
            Self::Italy => "Italy",
            Self::France => "France",
            Self::Sweden => "Sweden",
            Self::Israel => "Israel",
            Self::Other => "Other",
        }
    }

    pub fn short_code(self) -> &'static str {
        match self {
            Self::Usa => "US",
            Self::Germany => "DE",
            Self::Ussr => "SU",
            Self::Britain => "GB",
            Self::Japan => "JP",
            Self::China => "CN",
            Self::Italy => "IT",
            Self::France => "FR",
            Self::Sweden => "SE",
            Self::Israel => "IL",
            Self::Other => "??",
        }
    }

    pub fn accent_rgb(self) -> [u8; 3] {
        match self {
            Self::Usa => [78, 138, 224],
            Self::Germany => [156, 166, 180],
            Self::Ussr => [216, 76, 68],
            Self::Britain => [72, 168, 136],
            Self::Japan => [226, 98, 128],
            Self::China => [232, 174, 58],
            Self::Italy => [84, 184, 108],
            Self::France => [98, 136, 234],
            Self::Sweden => [226, 196, 68],
            Self::Israel => [92, 168, 238],
            Self::Other => [130, 140, 154],
        }
    }

    pub fn from_wt_country_str(s: &str) -> Option<Self> {
        let low = s.to_ascii_lowercase();
        let norm = low.strip_prefix("country_").unwrap_or(&low);
        match norm {
            "usa" | "us" => Some(Self::Usa),
            "germany" | "germ" | "de" => Some(Self::Germany),
            "ussr" | "ru" | "su" => Some(Self::Ussr),
            "britain" | "uk" | "gb" => Some(Self::Britain),
            "japan" | "jp" | "jpn" => Some(Self::Japan),
            "china" | "cn" | "chn" => Some(Self::China),
            "italy" | "it" | "ita" => Some(Self::Italy),
            "france" | "fr" | "fra" => Some(Self::France),
            "sweden" | "sw" | "se" | "fin" | "fn" => Some(Self::Sweden),
            "israel" | "il" | "isr" => Some(Self::Israel),
            _ => None,
        }
    }
}

/// High-level vehicle class for Explorer filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VehicleCategory {
    Ground,
    Aircraft,
    Helicopter,
    Naval,
    Other,
}

impl VehicleCategory {
    pub const ALL: [Self; 5] = [
        Self::Ground,
        Self::Aircraft,
        Self::Helicopter,
        Self::Naval,
        Self::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ground => "Ground",
            Self::Aircraft => "Aircraft",
            Self::Helicopter => "Helicopter",
            Self::Naval => "Naval",
            Self::Other => "Other",
        }
    }

    fn from_unit_class(unit_class: &str, pack_path_lower: &str) -> Self {
        let c = unit_class.to_ascii_lowercase();
        if c.contains("helicopter") || pack_path_lower.contains("/helicopters/") {
            Self::Helicopter
        } else if c.contains("tank") || c.contains("spaa") || pack_path_lower.contains("/tanks/") {
            Self::Ground
        } else if c.contains("ship") || c.contains("boat") || pack_path_lower.contains("/ships/") {
            Self::Naval
        } else if c.contains("fighter")
            || c.contains("bomber")
            || c.contains("assault")
            || c.contains("aircraft")
            || pack_path_lower.contains("/aircrafts/")
        {
            Self::Aircraft
        } else {
            Self::Other
        }
    }
}

/// Enriched vehicle entry shown inside the in-app War Thunder Model Explorer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VehicleCatalogEntry {
    pub model_name: String,
    pub display_name: String,
    pub country: VehicleCountry,
    pub category: VehicleCategory,
    pub rank: Option<u8>,
    pub grp_path: PathBuf,
    pub cached_wtveh: Option<PathBuf>,
}

/// Metadata + shaded software-rendered preview image returned by [`render_vehicle_preview`].
#[derive(Debug, Clone)]
pub struct VehiclePreview {
    pub image: RgbaTexture,
    pub lod_count: usize,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub node_count: usize,
}

#[derive(Clone)]
struct WpcostMeta {
    country: VehicleCountry,
    category: VehicleCategory,
    rank: Option<u8>,
}

/// Parse Valve's `libraryfolders.vdf` text and return all library paths, prioritizing any block
/// that contains War Thunder's Steam App ID (`236390`).
pub fn parse_steam_library_vdf(text: &str) -> Vec<PathBuf> {
    let mut wt_libs = Vec::new();
    let mut other_libs = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_has_wt = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        let tokens = extract_quoted_tokens(line);
        if tokens.len() >= 2 {
            let key = tokens[0].to_ascii_lowercase();
            if key == "path" {
                if let Some(prev) = cur_path.take() {
                    let p = PathBuf::from(prev.replace("\\\\", "\\"));
                    if cur_has_wt {
                        wt_libs.push(p);
                    } else {
                        other_libs.push(p);
                    }
                }
                cur_path = Some(tokens[1].clone());
                cur_has_wt = false;
            } else if key == "236390" {
                cur_has_wt = true;
            }
        }
    }
    if let Some(prev) = cur_path {
        let p = PathBuf::from(prev.replace("\\\\", "\\"));
        if cur_has_wt {
            wt_libs.push(p);
        } else {
            other_libs.push(p);
        }
    }
    wt_libs.extend(other_libs);
    wt_libs
}

fn extract_quoted_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut s = String::new();
            while let Some(nc) = chars.next() {
                if nc == '"' {
                    break;
                }
                if nc == '\\'
                    && let Some(&esc) = chars.peek()
                {
                    if esc == '"' || esc == '\\' {
                        s.push(chars.next().unwrap());
                        continue;
                    }
                }
                s.push(nc);
            }
            out.push(s);
        }
    }
    out
}

/// Infer country from War Thunder `.grp` stem or model name prefix when `wpcost.blk` has no entry.
pub fn infer_country_from_name(name: &str) -> Option<VehicleCountry> {
    let low = name.to_ascii_lowercase();
    const PREFIXES: &[(&str, VehicleCountry)] = &[
        ("usa_", VehicleCountry::Usa),
        ("us_", VehicleCountry::Usa),
        ("germ_", VehicleCountry::Germany),
        ("ger_", VehicleCountry::Germany),
        ("de_", VehicleCountry::Germany),
        ("pzkpfw_", VehicleCountry::Germany),
        ("sdkfz_", VehicleCountry::Germany),
        ("bf_", VehicleCountry::Germany),
        ("fw_", VehicleCountry::Germany),
        ("ussr_", VehicleCountry::Ussr),
        ("ru_", VehicleCountry::Ussr),
        ("su_", VehicleCountry::Ussr),
        ("mig_", VehicleCountry::Ussr),
        ("yak_", VehicleCountry::Ussr),
        ("il_", VehicleCountry::Ussr),
        ("uk_", VehicleCountry::Britain),
        ("gb_", VehicleCountry::Britain),
        ("spitfire", VehicleCountry::Britain),
        ("jp_", VehicleCountry::Japan),
        ("jpn_", VehicleCountry::Japan),
        ("ki_", VehicleCountry::Japan),
        ("cn_", VehicleCountry::China),
        ("chn_", VehicleCountry::China),
        ("it_", VehicleCountry::Italy),
        ("ita_", VehicleCountry::Italy),
        ("fr_", VehicleCountry::France),
        ("fra_", VehicleCountry::France),
        ("sw_", VehicleCountry::Sweden),
        ("se_", VehicleCountry::Sweden),
        ("saab_", VehicleCountry::Sweden),
        ("fn_", VehicleCountry::Sweden),
        ("il_", VehicleCountry::Israel),
        ("isr_", VehicleCountry::Israel),
    ];
    // Handle `il_` vs `il_2` carefully: `il_2`/`il_10`/`il_28` are Soviet aircraft, `il_` tanks are Israel.
    if low.starts_with("il_") {
        if low.starts_with("il_2")
            || low.starts_with("il_4")
            || low.starts_with("il_10")
            || low.starts_with("il_28")
        {
            return Some(VehicleCountry::Ussr);
        }
        return Some(VehicleCountry::Israel);
    }
    for &(pfx, country) in PREFIXES {
        if pfx == "il_" {
            continue;
        }
        if low.starts_with(pfx) {
            return Some(country);
        }
    }
    None
}

/// Parse War Thunder's semicolon-delimited `lang/units.csv` localization table into `key -> English`.
pub fn parse_units_csv(bytes: &[u8]) -> HashMap<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut shop_names: HashMap<String, String> = HashMap::new();
    let mut fallback_names: HashMap<String, String> = HashMap::new();

    for line in text.lines() {
        let mut fields = line.split(';');
        let Some(raw_key) = fields.next() else {
            continue;
        };
        let Some(raw_en) = fields.next() else {
            continue;
        };
        let key = raw_key
            .trim()
            .trim_matches('"')
            .trim_start_matches('\u{feff}')
            .to_ascii_lowercase();
        let val = raw_en.trim().trim_matches('"').to_string();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        if let Some(stem) = key.strip_suffix("_shop") {
            shop_names.entry(stem.to_string()).or_insert(val);
        } else if let Some(stem) = key.strip_suffix("_0") {
            fallback_names.entry(stem.to_string()).or_insert(val);
        }
    }

    for (k, v) in fallback_names {
        shop_names.entry(k).or_insert(v);
    }
    shop_names
}

fn load_wpcost_metadata(game_dir: &Path) -> HashMap<String, WpcostMeta> {
    let mut out = HashMap::new();
    for rel in ["patch/char.vromfs.bin", "char.vromfs.bin"] {
        let path = game_dir.join(rel);
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let Ok(vfs) = vromfs::Vromfs::parse(&raw) else {
            continue;
        };
        let shared = vromfs::shared_context(&vfs).ok().flatten();
        let Some(file) = vfs
            .files
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case("config/wpcost.blk"))
        else {
            continue;
        };
        let Ok(root) = blk::parse(&file.data, shared.as_ref()) else {
            continue;
        };
        for block in &root.blocks {
            let mut country = None;
            let mut unit_class = "";
            let mut rank = None;
            for (k, v) in &block.params {
                match (k.as_str(), v) {
                    ("country", blk::Value::Str(s)) => {
                        country = VehicleCountry::from_wt_country_str(s);
                    }
                    ("unitClass", blk::Value::Str(s)) => {
                        unit_class = s.as_str();
                    }
                    ("rank", blk::Value::Int(r)) if *r > 0 && *r < 30 => {
                        rank = Some(*r as u8);
                    }
                    _ => {}
                }
            }
            if let Some(c) = country {
                let id = block.name.to_ascii_lowercase();
                let cat = VehicleCategory::from_unit_class(unit_class, "");
                out.entry(id).or_insert(WpcostMeta {
                    country: c,
                    category: cat,
                    rank,
                });
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn load_units_localization(game_dir: &Path) -> HashMap<String, String> {
    for rel in ["patch/lang.vromfs.bin", "lang.vromfs.bin"] {
        let path = game_dir.join(rel);
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let Ok(vfs) = vromfs::Vromfs::parse(&raw) else {
            continue;
        };
        if let Some(file) = vfs
            .files
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case("lang/units.csv"))
        {
            let map = parse_units_csv(&file.data);
            if !map.is_empty() {
                return map;
            }
        }
    }
    HashMap::new()
}

fn prettify_model_name(name: &str) -> String {
    name.split('_')
        .filter(|s| !s.is_empty())
        .map(|tok| {
            if tok.len() <= 3 && tok.chars().all(|c| c.is_ascii_alphanumeric()) {
                tok.to_ascii_uppercase()
            } else {
                let mut cs = tok.chars();
                match cs.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), cs.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build an enriched, country- & category-tagged catalog of every extractable vehicle in a local
/// War Thunder installation. Gracefully falls back to filename prefixes if `wpcost.blk` or
/// `units.csv` is absent.
pub fn build_vehicle_catalog(
    game_dir: &Path,
    cache_dir: &Path,
) -> Result<Vec<VehicleCatalogEntry>> {
    let discovered = discover_vehicles(game_dir, None)?;
    let wpcost = load_wpcost_metadata(game_dir);
    let loc = load_units_localization(game_dir);
    const NATION_PREFIXES: &[&str] = &[
        "usa", "germ", "ussr", "uk", "jp", "cn", "it", "fr", "sw", "il",
    ];

    let mut entries = Vec::with_capacity(discovered.len());
    for d in discovered {
        let model_l = d.model_name.to_ascii_lowercase();
        let grp_stem_l = d
            .grp_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let path_l = d
            .grp_path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();

        let mut candidates = vec![model_l.clone()];
        if !grp_stem_l.is_empty() && grp_stem_l != model_l {
            candidates.push(grp_stem_l.clone());
        }
        for pfx in NATION_PREFIXES {
            let c = format!("{pfx}_{model_l}");
            if c != grp_stem_l {
                candidates.push(c);
            }
        }

        let meta = candidates.iter().find_map(|c| wpcost.get(c));
        let display_name = candidates
            .iter()
            .find_map(|c| loc.get(c).cloned())
            .unwrap_or_else(|| prettify_model_name(&d.model_name));

        let country = meta
            .map(|m| m.country)
            .or_else(|| infer_country_from_name(&grp_stem_l))
            .or_else(|| infer_country_from_name(&model_l))
            .unwrap_or(VehicleCountry::Other);

        let category = meta
            .map(|m| m.category)
            .filter(|c| *c != VehicleCategory::Other)
            .unwrap_or_else(|| VehicleCategory::from_unit_class("", &path_l));

        let cached_path = cache_dir.join(format!("{}.wtveh", d.model_name));
        let cached_wtveh = cached_path.is_file().then_some(cached_path);

        entries.push(VehicleCatalogEntry {
            model_name: d.model_name,
            display_name,
            country,
            category,
            rank: meta.and_then(|m| m.rank),
            grp_path: d.grp_path,
            cached_wtveh,
        });
    }

    entries.sort_by(|a, b| {
        (a.country, a.category, a.display_name.to_ascii_lowercase()).cmp(&(
            b.country,
            b.category,
            b.display_name.to_ascii_lowercase(),
        ))
    });
    Ok(entries)
}

#[inline]
fn xform(m: &[f32; 16], p: [f32; 3]) -> Vec3 {
    let x = m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12];
    let y = m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13];
    let z = m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14];
    // Dagor left-handed Y-up -> right-handed Y-up
    Vec3::new(x, y, -z)
}

/// Software-render a fast, crisp 3D studio-shaded preview of a vehicle directly from its `.grp`
/// pack without decoding heavy 4K DDS textures (typically ~15–60 ms).
pub fn render_vehicle_preview(
    grp_path: &Path,
    model_name: &str,
    width: u32,
    height: u32,
    yaw_deg: f32,
    pitch_deg: f32,
) -> Result<VehiclePreview> {
    let w = width.clamp(128, 960) as usize;
    let h = height.clamp(96, 640) as usize;
    let mapped = vehicle::map(grp_path)
        .with_context(|| format!("mapping `.grp` pack {}", grp_path.display()))?;
    let pack = GrpPack::parse(&mapped).context("parsing `.grp` header")?;

    let model_res = pack.find(model_name, class_id::DYN_MODEL).ok_or_else(|| {
        anyhow!(
            "DynModel `{model_name}` not found in {}",
            grp_path.display()
        )
    })?;
    let skel_name = format!("{model_name}_skeleton");
    let skel_res = pack
        .find(&skel_name, class_id::GEOM_NODE_TREE)
        .ok_or_else(|| anyhow!("skeleton `{skel_name}` not found"))?;

    let model = DynModel::parse(pack.data(model_res)).context("parsing DynModel")?;
    let skel = GeomNodeTree::parse(pack.data(skel_res)).context("parsing GeomNodeTree")?;
    if model.lods.is_empty() {
        return Err(anyhow!("model `{model_name}` has 0 LODs"));
    }

    // Prefer LOD 1 when it has enough geometry for a clean silhouette (faster preview).
    let lod_tri_count = |lod_idx: usize| -> usize {
        let lod = &model.lods[lod_idx];
        lod.rigids
            .iter()
            .flat_map(|r| r.elems.iter())
            .chain(lod.skins.iter().flat_map(|s| s.elems.iter()))
            .map(|e| e.triangles)
            .sum()
    };
    let chosen_lod = if model.lods.len() > 1 && lod_tri_count(1) >= 1500 {
        1
    } else {
        0
    };
    let lod = &model.lods[chosen_lod];
    let node_map: HashMap<&str, &[f32; 16]> = skel
        .nodes
        .iter()
        .map(|n| (n.name.as_str(), &n.wtm))
        .collect();
    const IDENTITY: [f32; 16] = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];

    let mut tris: Vec<[Vec3; 3]> = Vec::new();
    let mut vert_count = 0usize;
    let mut lo = Vec3::splat(f32::MAX);
    let mut hi = Vec3::splat(f32::MIN);

    for r in &lod.rigids {
        let wtm = node_map.get(r.node.as_str()).copied().unwrap_or(&IDENTITY);
        for e in &r.elems {
            let Some(vd) = model.vdata.get(e.vdata) else {
                continue;
            };
            let start = e.first_index;
            let end = (start + e.triangles * 3).min(vd.indices.len());
            for tri in vd.indices[start..end].chunks_exact(3) {
                let Ok(v0) = model.vertex(vd, tri[0] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let Ok(v1) = model.vertex(vd, tri[2] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let Ok(v2) = model.vertex(vd, tri[1] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let p0 = xform(wtm, v0.pos);
                let p1 = xform(wtm, v1.pos);
                let p2 = xform(wtm, v2.pos);
                if p0.is_finite() && p1.is_finite() && p2.is_finite() {
                    lo = lo.min(p0).min(p1).min(p2);
                    hi = hi.max(p0).max(p1).max(p2);
                    tris.push([p0, p1, p2]);
                }
            }
            vert_count += e.triangles;
        }
    }
    for s in &lod.skins {
        for e in &s.elems {
            let Some(vd) = model.skin_vdata.get(e.vdata) else {
                continue;
            };
            let start = e.first_index;
            let end = (start + e.triangles * 3).min(vd.indices.len());
            for tri in vd.indices[start..end].chunks_exact(3) {
                let Ok(v0) = model.vertex(vd, tri[0] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let Ok(v1) = model.vertex(vd, tri[2] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let Ok(v2) = model.vertex(vd, tri[1] as usize + e.base_vertex as usize) else {
                    continue;
                };
                let p0 = Vec3::new(v0.pos[0], v0.pos[1], -v0.pos[2]);
                let p1 = Vec3::new(v1.pos[0], v1.pos[1], -v1.pos[2]);
                let p2 = Vec3::new(v2.pos[0], v2.pos[1], -v2.pos[2]);
                if p0.is_finite() && p1.is_finite() && p2.is_finite() {
                    lo = lo.min(p0).min(p1).min(p2);
                    hi = hi.max(p0).max(p1).max(p2);
                    tris.push([p0, p1, p2]);
                }
            }
            vert_count += e.triangles;
        }
    }

    if tris.is_empty() {
        return Err(anyhow!("model `{model_name}` produced 0 triangles"));
    }

    let center = (lo + hi) * 0.5;
    let extent = (hi - lo).max(Vec3::splat(0.1));
    let radius = (extent.length() * 0.5).max(0.25);

    let yaw = yaw_deg.to_radians();
    let pitch = pitch_deg.clamp(-75.0, 88.0).to_radians();
    let eye_dir = Vec3::new(
        yaw.cos() * pitch.cos(),
        pitch.sin(),
        yaw.sin() * pitch.cos(),
    )
    .normalize();
    let eye = center + eye_dir * (radius * 2.35);
    let view = Mat4::look_at_rh(eye, center, Vec3::Y);
    let aspect = w as f32 / h as f32;
    let proj = Mat4::perspective_rh(40.0f32.to_radians(), aspect, 0.05, radius * 10.0);
    let vp = proj * view;

    // Studio slate gradient backdrop with subtle vignette
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        let ny = y as f32 / h as f32;
        for x in 0..w {
            let nx = x as f32 / w as f32 - 0.5;
            let vig = (1.0 - (nx * nx * 0.8 + (ny - 0.45) * (ny - 0.45) * 0.65)).clamp(0.55, 1.0);
            let r = (22.0 + ny * 12.0) * vig;
            let g = (27.0 + ny * 14.0) * vig;
            let b = (36.0 + ny * 16.0) * vig;
            let o = (y * w + x) * 4;
            pixels[o] = r.round() as u8;
            pixels[o + 1] = g.round() as u8;
            pixels[o + 2] = b.round() as u8;
            pixels[o + 3] = 255;
        }
    }

    let mut depth = vec![f32::INFINITY; w * h];
    let key_dir = Vec3::new(0.58, 0.72, 0.38).normalize();
    let fill_dir = Vec3::new(-0.62, 0.28, -0.73).normalize();
    let wf = w as f32;
    let hf = h as f32;
    let base_col = Vec3::new(0.58, 0.63, 0.68);

    let project_pt = |p: Vec3| -> Option<(Vec3, f32)> {
        let clip = vp * p.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some((
            Vec3::new((ndc.x * 0.5 + 0.5) * wf, (0.5 - ndc.y * 0.5) * hf, ndc.z),
            clip.w,
        ))
    };

    for tri in &tris {
        let (Some((s0, _)), Some((s1, _)), Some((s2, _))) =
            (project_pt(tri[0]), project_pt(tri[1]), project_pt(tri[2]))
        else {
            continue;
        };
        let area = (s1.x - s0.x) * (s2.y - s0.y) - (s2.x - s0.x) * (s1.y - s0.y);
        if area.abs() < 0.05 {
            continue;
        }
        let n = (tri[1] - tri[0])
            .cross(tri[2] - tri[0])
            .normalize_or(Vec3::Y);
        let n = if n.dot(eye_dir) < 0.0 { -n } else { n };

        let diff_key = n.dot(key_dir).max(0.0);
        let diff_fill = n.dot(fill_dir).max(0.0);
        let hemi = (n.y * 0.5 + 0.5).clamp(0.0, 1.0);
        let half_v = (key_dir + eye_dir).normalize_or(key_dir);
        let spec = n.dot(half_v).max(0.0).powf(24.0) * 0.35;
        let rim = (1.0 - n.dot(eye_dir).abs()).powf(3.0) * 0.25;

        let lit = base_col * (0.20 + hemi * 0.22 + diff_key * 0.72 + diff_fill * 0.28)
            + Vec3::new(0.85, 0.90, 1.0) * (spec + rim);
        let cr = (lit.x.clamp(0.0, 1.0) * 255.0).round() as u8;
        let cg = (lit.y.clamp(0.0, 1.0) * 255.0).round() as u8;
        let cb = (lit.z.clamp(0.0, 1.0) * 255.0).round() as u8;

        let min_x = s0.x.min(s1.x).min(s2.x).floor().max(0.0) as i32;
        let max_x = s0.x.max(s1.x).max(s2.x).ceil().min(wf - 1.0) as i32;
        let min_y = s0.y.min(s1.y).min(s2.y).floor().max(0.0) as i32;
        let max_y = s0.y.max(s1.y).max(s2.y).ceil().min(hf - 1.0) as i32;
        let inv_area = 1.0 / area;

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = ((s1.x - px) * (s2.y - py) - (s2.x - px) * (s1.y - py)) * inv_area;
                let w1 = ((s2.x - px) * (s0.y - py) - (s0.x - px) * (s2.y - py)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                let z = s0.z * w0 + s1.z * w1 + s2.z * w2;
                let idx = (y as usize) * w + (x as usize);
                if z < depth[idx] && (0.0..=1.0).contains(&z) {
                    depth[idx] = z;
                    let o = idx * 4;
                    pixels[o] = cr;
                    pixels[o + 1] = cg;
                    pixels[o + 2] = cb;
                }
            }
        }
    }

    let image = RgbaTexture::new(width.clamp(128, 960), height.clamp(96, 640), pixels)?;
    Ok(VehiclePreview {
        image,
        lod_count: model.lods.len(),
        vertex_count: vert_count,
        triangle_count: tris.len(),
        node_count: skel.nodes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_steam_library_vdf_prioritizes_war_thunder() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Steam"
		"apps"
		{
			"228980"		"100"
		}
	}
	"1"
	{
		"path"		"G:\\Program Files (x86)\\Steam\\steamapps\\test"
		"apps"
		{
			"236390"		"162724000128"
		}
	}
}
"#;
        let libs = parse_steam_library_vdf(vdf);
        assert_eq!(libs.len(), 2);
        assert_eq!(
            libs[0],
            PathBuf::from(r"G:\Program Files (x86)\Steam\steamapps\test")
        );
    }

    #[test]
    fn country_inference_and_units_csv_work() {
        assert_eq!(
            infer_country_from_name("germ_pzkpfw_viii_maus"),
            Some(VehicleCountry::Germany)
        );
        assert_eq!(
            infer_country_from_name("saab_ja37di"),
            Some(VehicleCountry::Sweden)
        );
        assert_eq!(
            infer_country_from_name("mig_25pd"),
            Some(VehicleCountry::Ussr)
        );
        assert_eq!(
            infer_country_from_name("il_28sh"),
            Some(VehicleCountry::Ussr)
        );
        assert_eq!(
            infer_country_from_name("il_merkava_mk_4m"),
            Some(VehicleCountry::Israel)
        );

        let csv = b"\"germ_pzkpfw_VIII_maus_shop\";\"Maus\";\"Maus\"\n\"germ_pzkpfw_VIII_maus_0\";\"Pz.Kpfw. VIII Maus\"\n";
        let map = parse_units_csv(csv);
        assert_eq!(
            map.get("germ_pzkpfw_viii_maus").map(String::as_str),
            Some("Maus")
        );
    }

    #[test]
    #[ignore = "scans local War Thunder install when present"]
    fn live_detect_catalog_and_preview() {
        let dirs = crate::detect_war_thunder_dirs();
        println!("detected WT dirs: {dirs:?}");
        assert!(!dirs.is_empty(), "expected at least one WT install");
        let t0 = std::time::Instant::now();
        let cache = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../samples/models");
        let catalog = build_vehicle_catalog(&dirs[0], &cache).expect("build catalog");
        println!(
            "catalog built in {:?}: {} vehicles",
            t0.elapsed(),
            catalog.len()
        );
        assert!(catalog.len() > 1000, "expected >1000 vehicles");

        let mut counts = std::collections::BTreeMap::new();
        for e in &catalog {
            *counts.entry(e.country).or_insert(0usize) += 1;
        }
        println!("country counts: {counts:?}");

        let maus = catalog
            .iter()
            .find(|e| e.model_name.eq_ignore_ascii_case("pzkpfw_VIII_maus"))
            .expect("Maus present");
        println!(
            "Maus -> display={:?} country={:?} cat={:?} rank={:?} cached={}",
            maus.display_name,
            maus.country,
            maus.category,
            maus.rank,
            maus.cached_wtveh.is_some()
        );
        assert_eq!(maus.country, VehicleCountry::Germany);

        let tp = std::time::Instant::now();
        let preview =
            render_vehicle_preview(&maus.grp_path, &maus.model_name, 480, 290, 38.0, 20.0)
                .expect("render preview");
        println!(
            "Maus preview rendered in {:?}: {} tris, {} LODs, {} nodes",
            tp.elapsed(),
            preview.triangle_count,
            preview.lod_count,
            preview.node_count
        );
        assert!(preview.triangle_count > 500);
        // Save preview PNG into workspace scratch for optional inspection if desired
        if let Some(img) = image::RgbaImage::from_raw(
            preview.image.width,
            preview.image.height,
            preview.image.data,
        ) {
            let out = std::env::temp_dir().join("wt_maus_explorer_preview.png");
            let _ = img.save(&out);
            println!("saved preview to {}", out.display());
        }
    }
}
