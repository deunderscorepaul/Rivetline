//! Lossless parser, formatter, analyzer, and validator for War Thunder text `.blk` custom skin files.
//!
//! Supports both aircraft skins (e.g., multi-variant `saab_jas39a.blk` / `saab_jas39c*.blk` with
//! `_c`, `_n`, `jet_flame_diamonds`, `aircraft_normal_detail_n`) and tank skins (e.g.,
//! `germ_leopard_2a6.blk` with `replace_tex` / `set_tex`, `camo_skin_tex`, multi-part
//! `body`/`turret`/`gun`, and tileable camo swatches like `ger_camo_bronzegruen`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BlkError {
    #[error("I/O error reading/writing `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("BLK parse error at line {line}, col {col}: {message}")]
    Parse {
        line: usize,
        col: usize,
        message: String,
    },
}

pub type Result<T> = std::result::Result<T, BlkError>;

/// Low-level AST node in a Dagor text `.blk` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BlkItem {
    /// A typed key-value property, e.g. `name:t="user"` or `scale:r=1.5`.
    Param {
        key: String,
        type_tag: String,
        value: String,
    },
    /// A nested named block, e.g. `replace_tex { ... }` or `set_tex { ... }`.
    Block { name: String, items: Vec<BlkItem> },
}

/// Complete parsed `.blk` document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlkDocument {
    pub items: Vec<BlkItem>,
}

impl BlkDocument {
    /// Parse a Dagor text `.blk` string into a [`BlkDocument`].
    pub fn parse(input: &str) -> Result<Self> {
        let mut parser = Parser::new(input);
        let items = parser.parse_items(false)?;
        Ok(Self { items })
    }

    /// Parse a `.blk` file from disk.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).map_err(|source| BlkError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&raw)
    }

    /// Serialize the document back to canonical War Thunder `.blk` text syntax.
    pub fn to_blk_string(&self) -> String {
        let mut out = String::new();
        write_items(&self.items, 0, &mut out);
        out
    }

    /// Write the document to disk.
    pub fn write_to_file(&self, path: &Path) -> Result<()> {
        fs::write(path, self.to_blk_string()).map_err(|source| BlkError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Look up the first string parameter (`:t`) with the given key at top level.
    pub fn get_text(&self, key: &str) -> Option<&str> {
        self.items.iter().find_map(|item| match item {
            BlkItem::Param {
                key: k,
                type_tag,
                value,
            } if k == key && type_tag == "t" => Some(value.as_str()),
            _ => None,
        })
    }
}

fn write_items(items: &[BlkItem], indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    for (idx, item) in items.iter().enumerate() {
        match item {
            BlkItem::Param {
                key,
                type_tag,
                value,
            } => {
                if type_tag == "t" {
                    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
                    out.push_str(&format!("{pad}{key}:t=\"{escaped}\"\n"));
                } else {
                    out.push_str(&format!("{pad}{key}:{type_tag}={value}\n"));
                }
            }
            BlkItem::Block { name, items: inner } => {
                if idx > 0 && indent == 0 {
                    out.push('\n');
                }
                out.push_str(&format!("{pad}{name}{{\n"));
                write_items(inner, indent + 1, out);
                out.push_str(&format!("{pad}}}\n"));
            }
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        // Skip UTF-8 BOM if present
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<u8> {
        self.bytes.get(self.pos + 1).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() || b == b';' {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'/') {
                while let Some(b) = self.bump() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'*') {
                self.bump();
                self.bump();
                while let Some(b) = self.bump() {
                    if b == b'*' && self.peek() == Some(b'/') {
                        self.bump();
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn err(&self, message: impl Into<String>) -> BlkError {
        BlkError::Parse {
            line: self.line,
            col: self.col,
            message: message.into(),
        }
    }

    fn parse_items(&mut self, inside_block: bool) -> Result<Vec<BlkItem>> {
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => {
                    if inside_block {
                        return Err(self.err("unexpected EOF before closing `}`"));
                    }
                    break;
                }
                Some(b'}') => {
                    if inside_block {
                        self.bump();
                        break;
                    }
                    return Err(self.err("unexpected closing `}` at top level"));
                }
                Some(_) => {
                    items.push(self.parse_item()?);
                }
            }
        }
        Ok(items)
    }

    fn parse_ident_or_quoted(&mut self) -> Result<String> {
        self.skip_ws_and_comments();
        if self.peek() == Some(b'"') || self.peek() == Some(b'\'') {
            return self.parse_quoted_string();
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$' | b'/') {
                self.bump();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(self.err("expected identifier"));
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_quoted_string(&mut self) -> Result<String> {
        let quote = self
            .bump()
            .ok_or_else(|| self.err("expected string quote"))?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == quote {
                self.bump();
                return Ok(out);
            }
            if b == b'\\' {
                self.bump();
                let esc = self.bump().ok_or_else(|| self.err("unterminated escape"))?;
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'"' => out.push('"'),
                    b'\'' => out.push('\''),
                    b'\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other as char);
                    }
                }
            } else {
                // Advance full UTF-8 scalar safely
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("invalid UTF-8 in string"))?;
                for _ in 0..ch.len_utf8() {
                    self.bump();
                }
                out.push(ch);
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn parse_item(&mut self) -> Result<BlkItem> {
        let name = self.parse_ident_or_quoted()?;
        self.skip_ws_and_comments();
        match self.peek() {
            Some(b'{') => {
                self.bump();
                let items = self.parse_items(true)?;
                Ok(BlkItem::Block { name, items })
            }
            Some(b':') => {
                self.bump();
                let type_tag = self.parse_ident_or_quoted()?;
                self.skip_ws_and_comments();
                if self.peek() != Some(b'=') {
                    return Err(self.err(format!("expected `=` after `{name}:{type_tag}`")));
                }
                self.bump();
                self.skip_ws_and_comments();
                let value = if self.peek() == Some(b'"') || self.peek() == Some(b'\'') {
                    self.parse_quoted_string()?
                } else {
                    let start = self.pos;
                    while let Some(b) = self.peek() {
                        if b == b'\n' || b == b'\r' || b == b';' || b == b'}' {
                            break;
                        }
                        if b == b'/' && matches!(self.peek_next(), Some(b'/' | b'*')) {
                            break;
                        }
                        self.bump();
                    }
                    self.src[start..self.pos].trim().to_string()
                };
                Ok(BlkItem::Param {
                    key: name,
                    type_tag,
                    value,
                })
            }
            other => Err(self.err(format!(
                "expected `{{` or `:` after `{name}`, found `{}`",
                other.map(|b| b as char).unwrap_or('?')
            ))),
        }
    }
}

/// Texture redirection block kind in War Thunder skin `.blk` files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MappingKind {
    /// `replace_tex { from:t="..."; to:t="..."; }`
    ReplaceTex,
    /// `set_tex { from:t="..."; to:t="..."; param:t="camo_skin_tex"; }`
    SetTex,
}

/// Semantic role inferred from a War Thunder texture asset name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureRole {
    /// Diffuse / Albedo color texture (`*_c*`). For tanks, Alpha is the camo passthrough mask.
    AlbedoColor,
    /// Dagor packed Normal + Material texture (`*_n*`): R=smoothness, G=DX Normal Y, B=metallic, A=Normal X.
    PackedNormal,
    /// Damaged albedo (`*_c_dmg*`).
    DamageAlbedo,
    /// Damaged packed normal (`*_n_dmg*`).
    DamageNormal,
    /// Tiled micro-detail normal map (`*normal_detail_n*`).
    NormalDetail,
    /// Tileable tank camouflage swatch (`*_camo_*`).
    CamoSwatch,
    /// Aircraft afterburner / jet exhaust texture (`*jet_flame*`).
    JetFlame,
    /// Any other custom texture override.
    Other,
}

/// Vehicle sub-part inferred from a texture's `from` wildcard or filename.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VehiclePart {
    Body,
    Turret,
    Gun,
    Tracks,
    Airframe,
    Cockpit,
    Auxiliary(String),
}

/// High-level representation of one `replace_tex` or `set_tex` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureMapping {
    pub kind: MappingKind,
    pub from: String,
    pub to: String,
    pub param: Option<String>,
    pub role: TextureRole,
    pub part: VehiclePart,
}

impl TextureMapping {
    pub fn new(kind: MappingKind, from: String, to: String, param: Option<String>) -> Self {
        let role = infer_texture_role(&from, &to);
        let part = infer_vehicle_part(&from, role);
        Self {
            kind,
            from,
            to,
            param,
            role,
            part,
        }
    }

    /// Normalized wildcard prefix with trailing `*` stripped.
    pub fn from_stem(&self) -> &str {
        self.from.trim_end_matches('*')
    }
}

/// Infer the Dagor semantic texture role from its `from` wildcard and `to` filename.
pub fn infer_texture_role(from: &str, to: &str) -> TextureRole {
    let f = from.trim_end_matches('*').to_ascii_lowercase();
    let t = Path::new(to)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if f.contains("jet_flame") || t.contains("jet_flame") {
        return TextureRole::JetFlame;
    }
    if f.contains("normal_detail") || t.contains("normal_detail") {
        return TextureRole::NormalDetail;
    }
    if f.ends_with("_c_dmg") || t.ends_with("_c_dmg") {
        return TextureRole::DamageAlbedo;
    }
    if f.ends_with("_n_dmg") || t.ends_with("_n_dmg") {
        return TextureRole::DamageNormal;
    }
    let has_map_suffix = f.ends_with("_c")
        || t.ends_with("_c")
        || f.ends_with("_n")
        || t.ends_with("_n")
        || f.ends_with("_a")
        || t.ends_with("_a");
    if (f.contains("_camo_") || t.contains("_camo_")) && !has_map_suffix {
        return TextureRole::CamoSwatch;
    }
    if f.ends_with("_n") || t.ends_with("_n") {
        return TextureRole::PackedNormal;
    }
    if f.ends_with("_c") || t.ends_with("_c") || f.ends_with("_a") || t.ends_with("_a") {
        return TextureRole::AlbedoColor;
    }
    TextureRole::Other
}

/// Infer which vehicle part a mapping targets.
pub fn infer_vehicle_part(from: &str, role: TextureRole) -> VehiclePart {
    let f = from.trim_end_matches('*').to_ascii_lowercase();
    match role {
        TextureRole::JetFlame => return VehiclePart::Auxiliary("jet_flame".into()),
        TextureRole::NormalDetail => return VehiclePart::Auxiliary("normal_detail".into()),
        TextureRole::CamoSwatch => return VehiclePart::Auxiliary("camo_swatch".into()),
        _ => {}
    }
    if f.contains("_turret_") || f.ends_with("_turret") {
        VehiclePart::Turret
    } else if f.contains("_body_") || f.ends_with("_body") || f.contains("_hull_") {
        VehiclePart::Body
    } else if f.contains("_gun_") || f.ends_with("_gun") {
        VehiclePart::Gun
    } else if f.contains("_track") {
        VehiclePart::Tracks
    } else if f.contains("glass") {
        VehiclePart::Auxiliary("glass".into())
    } else if f.contains("cockpit")
        || f.contains("interior")
        || f.contains("inside")
        || f.contains("gauge")
    {
        VehiclePart::Cockpit
    } else if f.contains("addarmor") {
        VehiclePart::Auxiliary("addarmor".into())
    } else {
        VehiclePart::Airframe
    }
}

/// Broad vehicle class inferred from a skin's `.blk` mappings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkinVehicleKind {
    Aircraft,
    Tank,
    Unknown,
}

/// Parsed single `.blk` skin variant (one file inside a `UserSkins/` folder).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinBlk {
    pub path: PathBuf,
    pub variant_id: String,
    pub skin_name: Option<String>,
    pub mappings: Vec<TextureMapping>,
    pub document: BlkDocument,
}

impl SkinBlk {
    pub fn from_file(path: &Path) -> Result<Self> {
        let document = BlkDocument::from_file(path)?;
        let variant_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let skin_name = document.get_text("name").map(str::to_string);
        let mut mappings = Vec::new();
        for item in &document.items {
            if let BlkItem::Block { name, items } = item {
                let kind = match name.as_str() {
                    "replace_tex" => MappingKind::ReplaceTex,
                    "set_tex" => MappingKind::SetTex,
                    _ => continue,
                };
                let mut from = None;
                let mut to = None;
                let mut param = None;
                for prop in items {
                    if let BlkItem::Param { key, value, .. } = prop {
                        match key.as_str() {
                            "from" => from = Some(value.clone()),
                            "to" => to = Some(value.clone()),
                            "param" => param = Some(value.clone()),
                            _ => {}
                        }
                    }
                }
                if let (Some(from), Some(to)) = (from, to) {
                    mappings.push(TextureMapping::new(kind, from, to, param));
                }
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            variant_id,
            skin_name,
            mappings,
            document,
        })
    }

    /// Infer whether this `.blk` targets a tank or an aircraft.
    pub fn infer_vehicle_kind(&self) -> SkinVehicleKind {
        let has_tank_part = self.mappings.iter().any(|m| {
            matches!(
                m.part,
                VehiclePart::Body | VehiclePart::Turret | VehiclePart::Gun | VehiclePart::Tracks
            ) || m.role == TextureRole::CamoSwatch
                || m.param.as_deref() == Some("camo_skin_tex")
        });
        if has_tank_part {
            return SkinVehicleKind::Tank;
        }
        let has_aircraft_hint = self.mappings.iter().any(|m| {
            matches!(
                m.role,
                TextureRole::JetFlame | TextureRole::NormalDetail | TextureRole::PackedNormal
            ) || m.part == VehiclePart::Airframe
        });
        if has_aircraft_hint {
            SkinVehicleKind::Aircraft
        } else {
            SkinVehicleKind::Unknown
        }
    }

    /// Build a fresh [`BlkDocument`] for a sibling variant (e.g. `saab_jas39c_hungary`),
    /// rewriting `from` prefixes according to `prefix_map` while keeping all `to` texture files identical.
    pub fn derive_variant(&self, prefix_map: &[(String, String)]) -> BlkDocument {
        let mut items = Vec::new();
        items.push(BlkItem::Param {
            key: "name".into(),
            type_tag: "t".into(),
            value: self.skin_name.clone().unwrap_or_else(|| "user".into()),
        });
        for m in &self.mappings {
            let mut from = m.from.clone();
            for (old_prefix, new_prefix) in prefix_map {
                if let Some(rest) = from.strip_prefix(old_prefix) {
                    from = format!("{new_prefix}{rest}");
                    break;
                }
            }
            let block_name = match m.kind {
                MappingKind::ReplaceTex => "replace_tex",
                MappingKind::SetTex => "set_tex",
            };
            let mut block_items = vec![
                BlkItem::Param {
                    key: "from".into(),
                    type_tag: "t".into(),
                    value: from,
                },
                BlkItem::Param {
                    key: "to".into(),
                    type_tag: "t".into(),
                    value: m.to.clone(),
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
                name: block_name.into(),
                items: block_items,
            });
        }
        BlkDocument { items }
    }
}

/// Validation issue found in a skin folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub severity: IssueSeverity,
    pub variant: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueSeverity {
    Error,
    Warning,
}

/// Complete War Thunder skin folder containing one or more variant `.blk` files and texture assets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinFolder {
    pub root: PathBuf,
    pub variants: Vec<SkinBlk>,
    /// All texture files discovered in `root` (`.dds`, `.tga`), keyed by filename.
    pub texture_files: BTreeMap<String, PathBuf>,
    /// Texture files present on disk that no `.blk` references.
    pub unreferenced_textures: Vec<String>,
    pub vehicle_kind: SkinVehicleKind,
}

impl SkinFolder {
    /// Open and scan a War Thunder skin folder (like a `UserSkins/<skin>` directory).
    pub fn open(dir: &Path) -> Result<Self> {
        let mut blk_paths = Vec::new();
        let mut texture_files = BTreeMap::new();

        let entries = fs::read_dir(dir).map_err(|source| BlkError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| BlkError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };
            let ext_lower = ext.to_ascii_lowercase();
            match ext_lower.as_str() {
                "blk" => blk_paths.push(path),
                "dds" | "tga" => {
                    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                        texture_files.insert(name.to_string(), path);
                    }
                }
                _ => {}
            }
        }
        blk_paths.sort();

        let mut variants = Vec::with_capacity(blk_paths.len());
        let mut referenced = BTreeSet::new();
        for blk_path in blk_paths {
            let skin = SkinBlk::from_file(&blk_path)?;
            for m in &skin.mappings {
                referenced.insert(m.to.clone());
            }
            variants.push(skin);
        }

        let unreferenced_textures = texture_files
            .keys()
            .filter(|name| !referenced.contains(*name))
            .cloned()
            .collect();

        let vehicle_kind = variants
            .iter()
            .map(SkinBlk::infer_vehicle_kind)
            .find(|&k| k != SkinVehicleKind::Unknown)
            .unwrap_or(SkinVehicleKind::Unknown);

        Ok(Self {
            root: dir.to_path_buf(),
            variants,
            texture_files,
            unreferenced_textures,
            vehicle_kind,
        })
    }

    /// Run static validation checks across all `.blk` files and texture files in this folder.
    pub fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if self.variants.is_empty() {
            issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                variant: None,
                message: "No `.blk` files found in skin folder".into(),
            });
            return issues;
        }

        for v in &self.variants {
            if v.skin_name.as_deref() != Some("user") {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Warning,
                    variant: Some(v.variant_id.clone()),
                    message: format!("Expected `name:t=\"user\"`, found {:?}", v.skin_name),
                });
            }
            if v.mappings.is_empty() {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Warning,
                    variant: Some(v.variant_id.clone()),
                    message: "No `replace_tex` or `set_tex` entries found".into(),
                });
            }
            for m in &v.mappings {
                let target_path = self.root.join(&m.to);
                if !target_path.exists() {
                    // Check for classic .tga/.dds extension mismatch
                    let stem = Path::new(&m.to)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    let alt = self
                        .texture_files
                        .keys()
                        .find(|k| Path::new(k).file_stem().and_then(|s| s.to_str()) == Some(stem));
                    let hint = match alt {
                        Some(other) => format!(" (extension mismatch? Found `{other}` on disk)"),
                        None => String::new(),
                    };
                    issues.push(ValidationIssue {
                        severity: IssueSeverity::Error,
                        variant: Some(v.variant_id.clone()),
                        message: format!(
                            "Referenced texture `{}` (for `{}`) does not exist{hint}",
                            m.to, m.from
                        ),
                    });
                }
            }
        }

        for extra in &self.unreferenced_textures {
            issues.push(ValidationIssue {
                severity: IssueSeverity::Warning,
                variant: None,
                message: format!(
                    "Texture `{extra}` is present on disk but unreferenced by any `.blk`"
                ),
            });
        }

        issues
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_roundtrip_replace_tex_set_tex_and_comments() {
        let src = r#"
// Mixed aircraft + tank fixed-skin syntax with comments
name:t="user"

replace_tex{
  from:t="saab_jas39c_c*"
  to:t="jas39c_c.dds"
}

/* Tank set_tex with camo_skin_tex param */
set_tex {
  from:t="m1a1_abrams_body_c*"
  to:t="m1a1_body.dds"
  param:t="camo_skin_tex"
}
"#;
        let doc = BlkDocument::parse(src).expect("parse");
        assert_eq!(doc.items.len(), 3);
        assert_eq!(doc.get_text("name"), Some("user"));
        let reparsed = BlkDocument::parse(&doc.to_blk_string()).expect("reparse");
        assert_eq!(doc, reparsed);
    }

    #[test]
    fn ja37_camo_c_and_interior_and_glass_and_tank_camo_swatch_classification() {
        let ja37_camo = TextureMapping::new(
            MappingKind::ReplaceTex,
            "saab_ja37_camo_c*".into(),
            "saab_ja37d_c.dds".into(),
            None,
        );
        assert_eq!(ja37_camo.role, TextureRole::AlbedoColor);
        assert_eq!(ja37_camo.part, VehiclePart::Airframe);

        let ja37_interior = TextureMapping::new(
            MappingKind::ReplaceTex,
            "saab_ja37_interior_c*".into(),
            "saab_aj37_interior_c.dds".into(),
            None,
        );
        assert_eq!(ja37_interior.role, TextureRole::AlbedoColor);
        assert_eq!(ja37_interior.part, VehiclePart::Cockpit);

        let gauge_glass = TextureMapping::new(
            MappingKind::ReplaceTex,
            "x_gauge_glass_c*".into(),
            "x_gauge_glass_c.dds".into(),
            None,
        );
        assert_eq!(gauge_glass.role, TextureRole::AlbedoColor);
        assert_eq!(gauge_glass.part, VehiclePart::Auxiliary("glass".into()));

        let ja37_blk = SkinBlk {
            path: PathBuf::from("saab_ja37.blk"),
            variant_id: "saab_ja37".into(),
            skin_name: Some("user".into()),
            mappings: vec![
                ja37_camo,
                TextureMapping::new(
                    MappingKind::ReplaceTex,
                    "saab_ja37_n*".into(),
                    "saab_ja37d_n.dds".into(),
                    None,
                ),
                ja37_interior,
                gauge_glass,
            ],
            document: BlkDocument::default(),
        };
        assert_eq!(ja37_blk.infer_vehicle_kind(), SkinVehicleKind::Aircraft);

        let tank_swatch = TextureMapping::new(
            MappingKind::ReplaceTex,
            "ger_camo_dunkelgelb*".into(),
            "ger_camo_dunkelgelb.tga".into(),
            None,
        );
        assert_eq!(tank_swatch.role, TextureRole::CamoSwatch);
        assert_eq!(
            tank_swatch.part,
            VehiclePart::Auxiliary("camo_swatch".into())
        );

        let tank_blk = SkinBlk {
            path: PathBuf::from("germ_pzkpfw_Maus.blk"),
            variant_id: "germ_pzkpfw_Maus".into(),
            skin_name: Some("user".into()),
            mappings: vec![tank_swatch],
            document: BlkDocument::default(),
        };
        assert_eq!(tank_blk.infer_vehicle_kind(), SkinVehicleKind::Tank);
    }
}
