//! Headless agent automation engine and Model Context Protocol (MCP) JSON-RPC 2.0 stdio server
//! for WT-SkinCraft.
//!
//! Enables AI agents (Antigravity, Claude Code, Cursor, Codex, Gemini CLI) and batch JSON scripts
//! to inspect War Thunder skins, attach `.wtveh`/`.glb`/`.obj` 3D models, paint PBR strokes,
//! project 2D/3D decals, add procedural camos & AO/curvature smart weathering, render preview PNGs
//! for visual self-verification, manage multi-variant `.blk` files, and export `UserSkins` / WT Live
//! `.zip` packages.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use glam::{Vec2, Vec3};
use image::{ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use texturecraft_geom::Ray;
use wt_dds::{ExportFormat, ExportOptions, read_texture};
use wt_project::{
    BrushSettings, CamoPreset, SkinLayer, SkinLayerKind, SkinProject, TextAlign, TextStyle,
    VariantTarget, WeatheringKind, render_text_rgba,
};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Stateful headless editing session manipulated by MCP tool calls or JSON batch scripts.
pub struct AgentSession {
    pub project: SkinProject,
}

impl Default for AgentSession {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentSession {
    pub fn new() -> Self {
        Self {
            project: SkinProject::empty_preview(),
        }
    }

    /// Return the JSON-Schema catalog of all tools exposed by the WT-SkinCraft MCP server.
    pub fn tool_definitions() -> Vec<Value> {
        vec![
            tool_def(
                "project_open_skin",
                "Open a War Thunder WT Live or UserSkins folder (.blk + .dds/.tga) into the active editing session.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string", "description": "Path to the War Thunder skin directory" }
                    }
                }),
            ),
            tool_def(
                "project_new_preview",
                "Reset the session to a clean starter preview project (optional width/height, default 1024).",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "size": { "type": "integer", "minimum": 32, "maximum": 4096 }
                    }
                }),
            ),
            tool_def(
                "project_open_wtskin",
                "Open a saved .wtskin project archive.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }),
            ),
            tool_def(
                "project_save_wtskin",
                "Save the current session to a portable .wtskin project archive.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }),
            ),
            tool_def(
                "project_get_state",
                "Inspect the active project: vehicle kind, 3D mesh, material bindings, all TextureSlots, layers, BLK variants, and undo depth.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "mesh_attach_vehicle",
                "Attach a 3D vehicle mesh from a portable .wtveh pack or external .glb / .gltf / .obj file.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string", "description": "Path to .wtveh, .glb, .gltf, or .obj file" }
                    }
                }),
            ),
            tool_def(
                "mesh_rebind_material",
                "Manually bind a 3D mesh material index to a TextureSlot index (or null to unbind).",
                json!({
                    "type": "object",
                    "required": ["material_index"],
                    "properties": {
                        "material_index": { "type": "integer", "minimum": 0 },
                        "slot_index": { "type": ["integer", "null"], "minimum": 0 }
                    }
                }),
            ),
            tool_def(
                "mesh_bake_maps",
                "Bake Ambient Occlusion, Curvature, World Height, Up-Normal, and World-Space Position maps for smart weathering and 3D frustum decal projection.",
                json!({
                    "type": "object",
                    "properties": {
                        "max_dim": { "type": "integer", "default": 512, "minimum": 64, "maximum": 2048 },
                        "ao_rays": { "type": "integer", "default": 12, "minimum": 4, "maximum": 32 }
                    }
                }),
            ),
            tool_def(
                "paint_uv_stroke",
                "Paint one or more PBR brush dabs along UV coordinates [u, v] in 0..1 on a TextureSlot (grouped into one undo step).",
                json!({
                    "type": "object",
                    "required": ["points"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "points": {
                            "type": "array",
                            "items": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                            "minItems": 1
                        },
                        "radius_uv": { "type": "number", "default": 0.025 },
                        "hardness": { "type": "number", "default": 0.75 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 3 },
                        "roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "metallic": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "camo_passthrough": { "type": "integer", "minimum": 0, "maximum": 255, "description": "Tank _c alpha: 0=block camo (custom paint), 255=allow camo" }
                    }
                }),
            ),
            tool_def(
                "paint_3d_ray",
                "Paint a PBR dab in 3D space via raycast (origin + dir) with optional X=0 mirror symmetry.",
                json!({
                    "type": "object",
                    "required": ["origin", "dir"],
                    "properties": {
                        "origin": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "dir": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "radius_uv": { "type": "number", "default": 0.025 },
                        "hardness": { "type": "number", "default": 0.75 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 3 },
                        "roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "metallic": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "camo_passthrough": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "symmetry_x": { "type": "boolean", "default": true }
                    }
                }),
            ),
            tool_def(
                "mesh_raycast",
                "Cast a 3D ray against the attached vehicle mesh and return the exact hit world position, surface normal, slot index, and UV.",
                json!({
                    "type": "object",
                    "required": ["origin", "dir"],
                    "properties": {
                        "origin": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "dir": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                    }
                }),
            ),
            tool_def(
                "text_stamp_uv",
                "Render razor-sharp anti-aliased vector text with optional outer outline & drop shadow and stamp it as a non-destructive 2D UV decal layer.",
                json!({
                    "type": "object",
                    "required": ["text"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "text": { "type": "string" },
                        "name": { "type": "string" },
                        "font": { "type": "string", "default": "impact" },
                        "font_size_px": { "type": "number", "default": 180.0 },
                        "fill_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "outline_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "outline_width_px": { "type": "number", "default": 14.0 },
                        "shadow_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "shadow_offset_px": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "letter_spacing_px": { "type": "number", "default": 4.0 },
                        "italic_deg": { "type": "number", "default": 0.0 },
                        "align": { "type": "string", "enum": ["left", "center", "right"], "default": "center" },
                        "center_uv": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "scale_uv": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "rotation_deg": { "type": "number", "default": 0.0 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "block_tank_camo": { "type": "boolean", "default": true },
                        "override_roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "override_metallic": { "type": "integer", "minimum": 0, "maximum": 255 }
                    }
                }),
            ),
            tool_def(
                "text_project_3d",
                "Render razor-sharp anti-aliased vector text with optional outer outline & drop shadow and project it in true 3D frustum space across UV seams.",
                json!({
                    "type": "object",
                    "required": ["text", "origin", "dir"],
                    "properties": {
                        "text": { "type": "string" },
                        "name": { "type": "string" },
                        "font": { "type": "string", "default": "impact" },
                        "font_size_px": { "type": "number", "default": 180.0 },
                        "fill_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "outline_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "outline_width_px": { "type": "number", "default": 14.0 },
                        "shadow_color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 4 },
                        "shadow_offset_px": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "letter_spacing_px": { "type": "number", "default": 4.0 },
                        "italic_deg": { "type": "number", "default": 0.0 },
                        "align": { "type": "string", "enum": ["left", "center", "right"], "default": "center" },
                        "origin": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "dir": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "size_m": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "height_m": { "type": "number", "description": "Aspect-locked physical text height in meters (ignored if size_m is given)" },
                        "depth_m": { "type": "number" },
                        "angle_cutoff_deg": { "type": "number", "default": 72.0 },
                        "rotation_deg": { "type": "number", "default": 0.0 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "mirror_x": { "type": "boolean", "default": false },
                        "span_all_parts": { "type": "boolean", "default": false },
                        "block_tank_camo": { "type": "boolean", "default": true },
                        "override_roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "override_metallic": { "type": "integer", "minimum": 0, "maximum": 255 }
                    }
                }),
            ),
            tool_def(
                "decal_stamp_uv",
                "Load an image (PNG/WEBP/TGA/JPG) and place a non-destructive 2D UV decal layer on a TextureSlot.",
                json!({
                    "type": "object",
                    "required": ["image_path"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "image_path": { "type": "string" },
                        "name": { "type": "string" },
                        "center_uv": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "scale_uv": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "rotation_deg": { "type": "number", "default": 0.0 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "block_tank_camo": { "type": "boolean", "default": true },
                        "override_roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "override_metallic": { "type": "integer", "minimum": 0, "maximum": 255 }
                    }
                }),
            ),
            tool_def(
                "decal_project_3d",
                "Load an image (PNG/WEBP/TGA/JPG) and project it in true 3D frustum space via raycast across UV seams and optionally all vehicle parts (hull+turret+gun).",
                json!({
                    "type": "object",
                    "required": ["image_path", "origin", "dir"],
                    "properties": {
                        "image_path": { "type": "string" },
                        "name": { "type": "string" },
                        "origin": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "dir": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                        "size_m": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                        "depth_m": { "type": "number" },
                        "angle_cutoff_deg": { "type": "number", "default": 72.0 },
                        "rotation_deg": { "type": "number", "default": 0.0 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "mirror_x": { "type": "boolean", "default": false },
                        "span_all_parts": { "type": "boolean", "default": true },
                        "block_tank_camo": { "type": "boolean", "default": true },
                        "override_roughness": { "type": "integer", "minimum": 0, "maximum": 255 },
                        "override_metallic": { "type": "integer", "minimum": 0, "maximum": 255 }
                    }
                }),
            ),
            tool_def(
                "camo_add_procedural",
                "Add a procedural camouflage layer (splinter, three_tone, ambush, winter, digital) with optional seam-free 3D tri-planar projection.",
                json!({
                    "type": "object",
                    "required": ["preset"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "preset": { "type": "string", "enum": ["splinter", "three_tone", "ambush", "winter", "digital"] },
                        "scale": { "type": "number", "default": 6.0 },
                        "seed": { "type": "integer", "default": 42 },
                        "opacity": { "type": "number", "default": 1.0 },
                        "triplanar_3d": { "type": "boolean", "default": false },
                        "block_tank_camo": { "type": "boolean", "default": true }
                    }
                }),
            ),
            tool_def(
                "weathering_add_smart",
                "Add a mesh-map-driven smart weathering layer (edge_chipping, crevice_grime, lower_hull_mud, top_dust_snow). Auto-bakes mesh maps if missing.",
                json!({
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "kind": { "type": "string", "enum": ["edge_chipping", "crevice_grime", "lower_hull_mud", "top_dust_snow"] },
                        "intensity": { "type": "number", "default": 0.8 },
                        "threshold": { "type": "number", "default": 0.55 },
                        "opacity": { "type": "number", "default": 0.85 },
                        "color": { "type": "array", "items": { "type": "integer" }, "minItems": 3, "maxItems": 3 },
                        "block_tank_camo": { "type": "boolean" }
                    }
                }),
            ),
            tool_def(
                "layer_set_props",
                "Modify visibility or opacity of a layer (automatically syncs linked cross-part 3D decals).",
                json!({
                    "type": "object",
                    "required": ["layer_index"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "layer_index": { "type": "integer", "minimum": 0 },
                        "visible": { "type": "boolean" },
                        "opacity": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
                    }
                }),
            ),
            tool_def(
                "layer_remove",
                "Delete a layer by index (also removes linked cross-part 3D decal siblings).",
                json!({
                    "type": "object",
                    "required": ["layer_index"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "layer_index": { "type": "integer", "minimum": 0 }
                    }
                }),
            ),
            tool_def(
                "slot_render_preview_png",
                "Save a PNG preview of a TextureSlot channel (albedo, camo_mask, roughness, metallic, normal_gl) so an agent can visually inspect its edits.",
                json!({
                    "type": "object",
                    "required": ["out_path"],
                    "properties": {
                        "slot_index": { "type": "integer", "minimum": 0 },
                        "channel": { "type": "string", "enum": ["albedo", "camo_mask", "roughness", "metallic", "normal_gl"], "default": "albedo" },
                        "max_dim": { "type": "integer", "default": 1024, "minimum": 32, "maximum": 4096 },
                        "out_path": { "type": "string" }
                    }
                }),
            ),
            tool_def(
                "blk_add_variant",
                "Clone the primary .blk variant with a new variant_id and optional from-prefix rewrite (for multi-variant skin exports).",
                json!({
                    "type": "object",
                    "required": ["variant_id"],
                    "properties": {
                        "variant_id": { "type": "string" },
                        "old_prefix": { "type": "string" },
                        "new_prefix": { "type": "string" }
                    }
                }),
            ),
            tool_def(
                "project_undo",
                "Undo the last editing operation.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "project_redo",
                "Redo the last undone editing operation.",
                json!({ "type": "object", "properties": {} }),
            ),
            tool_def(
                "export_userskins",
                "Export all textures + multi-variant .blk files to a War Thunder UserSkins folder.",
                json!({
                    "type": "object",
                    "required": ["out_dir"],
                    "properties": {
                        "out_dir": { "type": "string" },
                        "format": { "type": "string", "enum": ["dds_bc3", "dds_bc7", "tga32", "png32"], "default": "dds_bc3" },
                        "generate_mipmaps": { "type": "boolean", "default": true }
                    }
                }),
            ),
            tool_def(
                "export_wt_live_zip",
                "Export all textures + multi-variant .blk files into a ready-to-upload WT Live .zip bundle.",
                json!({
                    "type": "object",
                    "required": ["out_zip"],
                    "properties": {
                        "out_zip": { "type": "string" },
                        "format": { "type": "string", "enum": ["dds_bc3", "dds_bc7", "tga32"], "default": "dds_bc3" },
                        "generate_mipmaps": { "type": "boolean", "default": true }
                    }
                }),
            ),
        ]
    }

    /// Execute a named tool call with JSON arguments and return a structured JSON result.
    pub fn call_tool(&mut self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "project_open_skin" => {
                let path = req_str(args, "path")?;
                self.project = SkinProject::open_skin_folder(Path::new(path))?;
                Ok(self.state_json())
            }
            "project_new_preview" => {
                let mut proj = SkinProject::empty_preview();
                if let Some(title) = args.get("title").and_then(Value::as_str) {
                    proj.title = title.to_string();
                }
                if let Some(size) = args.get("size").and_then(Value::as_u64) {
                    let s = (size as u32).clamp(32, 4096);
                    let base = wt_dds::RgbaTexture::new(
                        s,
                        s,
                        vec![110, 118, 108, 255].repeat((s as usize) * (s as usize)),
                    )?;
                    proj.slots[0] = wt_project::TextureSlot::from_base_textures(
                        "preview".into(),
                        "Preview Surface".into(),
                        wt_blk::VehiclePart::Airframe,
                        wt_blk::TextureRole::AlbedoColor,
                        Some(&base),
                        None,
                        Some("custom_c.dds".into()),
                        Some("custom_n.dds".into()),
                    );
                }
                self.project = proj;
                Ok(self.state_json())
            }
            "project_open_wtskin" => {
                let path = req_str(args, "path")?;
                self.project = SkinProject::load_wtskin(Path::new(path))?;
                Ok(self.state_json())
            }
            "project_save_wtskin" => {
                let path = req_str(args, "path")?;
                self.project.save_wtskin(Path::new(path))?;
                Ok(json!({ "saved": path }))
            }
            "project_get_state" => Ok(self.state_json()),
            "mesh_attach_vehicle" => {
                let path_str = req_str(args, "path")?;
                let path = Path::new(path_str);
                let ext = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext == "wtveh" {
                    self.project.attach_vehicle_pack(path)?;
                } else {
                    self.project.attach_external_mesh(path)?;
                }
                Ok(self.state_json())
            }
            "mesh_rebind_material" => {
                let mat_idx = req_u64(args, "material_index")? as usize;
                let slot_idx = args
                    .get("slot_index")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize);
                self.project.rebind_material_slot(mat_idx, slot_idx);
                Ok(json!({
                    "material_index": mat_idx,
                    "slot_index": slot_idx,
                    "material_to_slot": self.project.material_to_slot,
                }))
            }
            "mesh_bake_maps" => {
                let max_dim = args.get("max_dim").and_then(Value::as_u64).unwrap_or(512) as u32;
                let ao_rays = args.get("ao_rays").and_then(Value::as_u64).unwrap_or(12) as u32;
                let baked = self.project.bake_all_slot_maps(max_dim, ao_rays);
                Ok(json!({ "baked_slots": baked, "max_dim": max_dim, "ao_rays": ao_rays }))
            }
            "paint_uv_stroke" => {
                let slot_idx = opt_slot(&self.project, args);
                let points = args
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow!("missing `points` array"))?;
                let brush = parse_brush(args)?;
                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                let mut dabs = 0usize;
                for pt in points {
                    let uv = parse_vec2(pt)?;
                    if slot.paint_uv_dab(uv, brush) {
                        dabs += 1;
                    }
                }
                Ok(json!({
                    "slot_index": slot_idx,
                    "dabs_applied": dabs,
                    "revision": slot.revision,
                }))
            }
            "paint_3d_ray" => {
                let origin = parse_vec3(
                    args.get("origin")
                        .ok_or_else(|| anyhow!("missing `origin`"))?,
                )?;
                let dir = parse_vec3(args.get("dir").ok_or_else(|| anyhow!("missing `dir`"))?)?
                    .normalize_or(Vec3::NEG_Z);
                let mut brush = parse_brush(args)?;
                if let Some(sym) = args.get("symmetry_x").and_then(Value::as_bool) {
                    brush.symmetry_x = sym;
                }
                let ray = Ray { origin, dir };
                if let Some((slot_idx, _, _, _)) = self.project.pick_3d(ray) {
                    self.project.push_undo_for_slot(slot_idx);
                }
                let hit = self.project.paint_3d(ray, brush);
                Ok(json!({ "hit": hit }))
            }
            "mesh_raycast" => {
                let origin = parse_vec3(
                    args.get("origin")
                        .ok_or_else(|| anyhow!("missing `origin`"))?,
                )?;
                let dir = parse_vec3(args.get("dir").ok_or_else(|| anyhow!("missing `dir`"))?)?
                    .normalize_or(Vec3::NEG_Z);
                if let Some((slot_idx, pos, nrm, uv)) = self.project.pick_3d(Ray { origin, dir }) {
                    Ok(json!({
                        "hit": true,
                        "slot_index": slot_idx,
                        "world_pos": pos.to_array(),
                        "world_normal": nrm.to_array(),
                        "uv": uv.to_array()
                    }))
                } else {
                    Ok(json!({ "hit": false }))
                }
            }
            "text_stamp_uv" => {
                let slot_idx = opt_slot(&self.project, args);
                let text = req_str(args, "text")?;
                let style = parse_text_style(args);
                let img = render_text_rgba(text, &style)?;
                let tw = img.width;
                let th = img.height;
                let aspect = (tw as f32 / th.max(1) as f32).clamp(0.1, 20.0);
                let label = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Text: {text}"));
                let center = args
                    .get("center_uv")
                    .map(parse_vec2)
                    .transpose()?
                    .unwrap_or(Vec2::splat(0.5));
                let mut layer = SkinLayer::new_decal(label, text, img, center.to_array());
                if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                    layer.opacity = (op as f32).clamp(0.0, 1.0);
                }
                if let SkinLayerKind::Decal {
                    scale_uv,
                    rotation_deg,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } = &mut layer.kind
                {
                    if let Some(sc) = args.get("scale_uv") {
                        *scale_uv = parse_vec2(sc)?.to_array();
                    } else {
                        let h = 0.12f32;
                        *scale_uv = [(h * aspect).min(0.95), h];
                    }
                    if let Some(rot) = args.get("rotation_deg").and_then(Value::as_f64) {
                        *rotation_deg = rot as f32;
                    }
                    if let Some(blk) = args.get("block_tank_camo").and_then(Value::as_bool) {
                        *block_tank_camo = blk;
                    }
                    if let Some(r) = args.get("override_roughness").and_then(Value::as_u64) {
                        *override_roughness = Some(r.min(255) as u8);
                    }
                    if let Some(m) = args.get("override_metallic").and_then(Value::as_u64) {
                        *override_metallic = Some(m.min(255) as u8);
                    }
                }
                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                slot.layers.push(layer);
                let layer_idx = slot.layers.len() - 1;
                slot.active_layer = Some(layer_idx);
                slot.recomposite();
                Ok(json!({
                    "slot_index": slot_idx,
                    "layer_index": layer_idx,
                    "rendered_size": [tw, th]
                }))
            }
            "text_project_3d" => {
                let text = req_str(args, "text")?;
                let style = parse_text_style(args);
                let img = render_text_rgba(text, &style)?;
                let tw = img.width;
                let th = img.height;
                let aspect = (tw as f32 / th.max(1) as f32).clamp(0.1, 20.0);
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Text: {text}"));
                let origin = parse_vec3(
                    args.get("origin")
                        .ok_or_else(|| anyhow!("missing `origin`"))?,
                )?;
                let dir = parse_vec3(args.get("dir").ok_or_else(|| anyhow!("missing `dir`"))?)?
                    .normalize_or(Vec3::NEG_Z);
                let mirror_x = args
                    .get("mirror_x")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let span_all = args
                    .get("span_all_parts")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let Some(affected_slots) = self.project.project_decal_3d_deferred(
                    Ray { origin, dir },
                    &name,
                    img,
                    mirror_x,
                    span_all,
                ) else {
                    bail!("3D raycast missed the vehicle mesh");
                };

                let primary_slot = self.project.active_slot;
                if let Some(slot) = self.project.slots.get_mut(primary_slot) {
                    if let Some(layer_idx) = slot.active_layer {
                        if let Some(layer) = slot.layers.get_mut(layer_idx) {
                            if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                                layer.opacity = (op as f32).clamp(0.0, 1.0);
                            }
                            if let SkinLayerKind::ProjectedDecal3D {
                                size_m,
                                depth_m,
                                angle_cutoff_deg,
                                rotation_deg,
                                block_tank_camo,
                                override_roughness,
                                override_metallic,
                                ..
                            } = &mut layer.kind
                            {
                                if let Some(sz) = args.get("size_m") {
                                    *size_m = parse_vec2(sz)?.to_array();
                                } else if let Some(hm) =
                                    args.get("height_m").and_then(Value::as_f64)
                                {
                                    let h = (hm as f32).max(0.02);
                                    *size_m = [h * aspect, h];
                                }
                                if let Some(d) = args.get("depth_m").and_then(Value::as_f64) {
                                    *depth_m = d as f32;
                                }
                                if let Some(a) =
                                    args.get("angle_cutoff_deg").and_then(Value::as_f64)
                                {
                                    *angle_cutoff_deg = a as f32;
                                }
                                if let Some(r) = args.get("rotation_deg").and_then(Value::as_f64) {
                                    *rotation_deg = r as f32;
                                }
                                if let Some(b) =
                                    args.get("block_tank_camo").and_then(Value::as_bool)
                                {
                                    *block_tank_camo = b;
                                }
                                if let Some(r) =
                                    args.get("override_roughness").and_then(Value::as_u64)
                                {
                                    *override_roughness = Some(r.min(255) as u8);
                                }
                                if let Some(m) =
                                    args.get("override_metallic").and_then(Value::as_u64)
                                {
                                    *override_metallic = Some(m.min(255) as u8);
                                }
                            }
                        }
                        slot.recomposite();
                        self.project
                            .sync_linked_decal_group(primary_slot, layer_idx);
                    }
                }
                Ok(json!({
                    "projected_slots": affected_slots,
                    "rendered_size": [tw, th],
                    "aspect": aspect
                }))
            }
            "decal_stamp_uv" => {
                let slot_idx = opt_slot(&self.project, args);
                let img_path = req_str(args, "image_path")?;
                let img = read_texture(Path::new(img_path))?;
                let src_name = Path::new(img_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("decal.png")
                    .to_string();
                let label = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Decal: {src_name}"));
                let center = args
                    .get("center_uv")
                    .map(parse_vec2)
                    .transpose()?
                    .unwrap_or(Vec2::splat(0.5));

                let mut layer = SkinLayer::new_decal(label, src_name, img, center.to_array());
                if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                    layer.opacity = (op as f32).clamp(0.0, 1.0);
                }
                if let SkinLayerKind::Decal {
                    scale_uv,
                    rotation_deg,
                    block_tank_camo,
                    override_roughness,
                    override_metallic,
                    ..
                } = &mut layer.kind
                {
                    if let Some(sc) = args.get("scale_uv") {
                        *scale_uv = parse_vec2(sc)?.to_array();
                    }
                    if let Some(rot) = args.get("rotation_deg").and_then(Value::as_f64) {
                        *rotation_deg = rot as f32;
                    }
                    if let Some(blk) = args.get("block_tank_camo").and_then(Value::as_bool) {
                        *block_tank_camo = blk;
                    }
                    if let Some(r) = args.get("override_roughness").and_then(Value::as_u64) {
                        *override_roughness = Some(r.min(255) as u8);
                    }
                    if let Some(m) = args.get("override_metallic").and_then(Value::as_u64) {
                        *override_metallic = Some(m.min(255) as u8);
                    }
                }

                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                slot.layers.push(layer);
                let layer_idx = slot.layers.len() - 1;
                slot.active_layer = Some(layer_idx);
                slot.recomposite();
                Ok(json!({ "slot_index": slot_idx, "layer_index": layer_idx }))
            }
            "decal_project_3d" => {
                let img_path = req_str(args, "image_path")?;
                let img = read_texture(Path::new(img_path))?;
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        Path::new(img_path)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("decal.png")
                            .to_string()
                    });
                let origin = parse_vec3(
                    args.get("origin")
                        .ok_or_else(|| anyhow!("missing `origin`"))?,
                )?;
                let dir = parse_vec3(args.get("dir").ok_or_else(|| anyhow!("missing `dir`"))?)?
                    .normalize_or(Vec3::NEG_Z);
                let mirror_x = args
                    .get("mirror_x")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let span_all = args
                    .get("span_all_parts")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);

                let Some(affected_slots) = self.project.project_decal_3d_deferred(
                    Ray { origin, dir },
                    &name,
                    img,
                    mirror_x,
                    span_all,
                ) else {
                    bail!("3D raycast missed the vehicle mesh");
                };

                // Apply optional size/depth/angle/rotation/opacity overrides and sync linked group
                let primary_slot = self.project.active_slot;
                if let Some(slot) = self.project.slots.get_mut(primary_slot) {
                    if let Some(layer_idx) = slot.active_layer {
                        if let Some(layer) = slot.layers.get_mut(layer_idx) {
                            if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                                layer.opacity = (op as f32).clamp(0.0, 1.0);
                            }
                            if let SkinLayerKind::ProjectedDecal3D {
                                size_m,
                                depth_m,
                                angle_cutoff_deg,
                                rotation_deg,
                                block_tank_camo,
                                override_roughness,
                                override_metallic,
                                ..
                            } = &mut layer.kind
                            {
                                if let Some(sz) = args.get("size_m") {
                                    *size_m = parse_vec2(sz)?.to_array();
                                }
                                if let Some(d) = args.get("depth_m").and_then(Value::as_f64) {
                                    *depth_m = d as f32;
                                }
                                if let Some(a) =
                                    args.get("angle_cutoff_deg").and_then(Value::as_f64)
                                {
                                    *angle_cutoff_deg = a as f32;
                                }
                                if let Some(r) = args.get("rotation_deg").and_then(Value::as_f64) {
                                    *rotation_deg = r as f32;
                                }
                                if let Some(b) =
                                    args.get("block_tank_camo").and_then(Value::as_bool)
                                {
                                    *block_tank_camo = b;
                                }
                                if let Some(r) =
                                    args.get("override_roughness").and_then(Value::as_u64)
                                {
                                    *override_roughness = Some(r.min(255) as u8);
                                }
                                if let Some(m) =
                                    args.get("override_metallic").and_then(Value::as_u64)
                                {
                                    *override_metallic = Some(m.min(255) as u8);
                                }
                            }
                        }
                        slot.recomposite();
                        self.project
                            .sync_linked_decal_group(primary_slot, layer_idx);
                    }
                }
                Ok(json!({ "projected_slots": affected_slots }))
            }
            "camo_add_procedural" => {
                let slot_idx = opt_slot(&self.project, args);
                let preset = match req_str(args, "preset")? {
                    "splinter" => CamoPreset::Splinter,
                    "three_tone" => CamoPreset::GermanThreeTone,
                    "ambush" => CamoPreset::AmbushDots,
                    "winter" => CamoPreset::WinterWhitewash,
                    "digital" => CamoPreset::DigitalUrban,
                    other => bail!("unknown camo preset `{other}`"),
                };
                let mut layer = SkinLayer::new_procedural_camo(preset);
                if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                    layer.opacity = (op as f32).clamp(0.0, 1.0);
                }
                let want_triplanar = args
                    .get("triplanar_3d")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let SkinLayerKind::ProceduralCamo {
                    scale,
                    seed,
                    block_tank_camo,
                    triplanar_3d,
                    ..
                } = &mut layer.kind
                {
                    if let Some(s) = args.get("scale").and_then(Value::as_f64) {
                        *scale = s as f32;
                    }
                    if let Some(sd) = args.get("seed").and_then(Value::as_u64) {
                        *seed = sd as u32;
                    }
                    if let Some(b) = args.get("block_tank_camo").and_then(Value::as_bool) {
                        *block_tank_camo = b;
                    }
                    *triplanar_3d = want_triplanar;
                }
                if want_triplanar
                    && self
                        .project
                        .slots
                        .get(slot_idx)
                        .is_some_and(|s| s.baked_maps.is_none())
                {
                    self.project.bake_all_slot_maps(1024, 8);
                }
                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                slot.layers.push(layer);
                let layer_idx = slot.layers.len() - 1;
                slot.active_layer = Some(layer_idx);
                slot.recomposite();
                Ok(json!({ "slot_index": slot_idx, "layer_index": layer_idx }))
            }
            "weathering_add_smart" => {
                let slot_idx = opt_slot(&self.project, args);
                let kind = match req_str(args, "kind")? {
                    "edge_chipping" => WeatheringKind::EdgeMetalChipping,
                    "crevice_grime" => WeatheringKind::PanelCreviceGrime,
                    "lower_hull_mud" => WeatheringKind::LowerHullMud,
                    "top_dust_snow" => WeatheringKind::TopDustSnow,
                    other => bail!("unknown weathering kind `{other}`"),
                };
                if self
                    .project
                    .slots
                    .get(slot_idx)
                    .is_some_and(|s| s.baked_maps.is_none())
                {
                    self.project.bake_all_slot_maps(1024, 12);
                }
                let mut layer = SkinLayer::new_smart_weathering(kind);
                if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                    layer.opacity = (op as f32).clamp(0.0, 1.0);
                }
                if let SkinLayerKind::SmartWeathering {
                    intensity,
                    threshold,
                    color,
                    block_tank_camo,
                    ..
                } = &mut layer.kind
                {
                    if let Some(i) = args.get("intensity").and_then(Value::as_f64) {
                        *intensity = i as f32;
                    }
                    if let Some(t) = args.get("threshold").and_then(Value::as_f64) {
                        *threshold = t as f32;
                    }
                    if let Some(c) = args.get("color") {
                        *color = parse_rgb(c)?;
                    }
                    if let Some(b) = args.get("block_tank_camo").and_then(Value::as_bool) {
                        *block_tank_camo = b;
                    }
                }
                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                slot.layers.push(layer);
                let layer_idx = slot.layers.len() - 1;
                slot.active_layer = Some(layer_idx);
                slot.recomposite();
                Ok(json!({ "slot_index": slot_idx, "layer_index": layer_idx }))
            }
            "layer_set_props" => {
                let slot_idx = opt_slot(&self.project, args);
                let layer_idx = req_u64(args, "layer_index")? as usize;
                self.project.push_undo_for_slot(slot_idx);
                let slot = self
                    .project
                    .slots
                    .get_mut(slot_idx)
                    .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
                let layer = slot
                    .layers
                    .get_mut(layer_idx)
                    .ok_or_else(|| anyhow!("invalid layer_index {layer_idx}"))?;
                if let Some(v) = args.get("visible").and_then(Value::as_bool) {
                    layer.visible = v;
                }
                if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
                    layer.opacity = (op as f32).clamp(0.0, 1.0);
                }
                slot.recomposite();
                self.project.sync_linked_decal_group(slot_idx, layer_idx);
                Ok(json!({ "slot_index": slot_idx, "layer_index": layer_idx }))
            }
            "layer_remove" => {
                let slot_idx = opt_slot(&self.project, args);
                let layer_idx = req_u64(args, "layer_index")? as usize;
                self.project.remove_layer_at(slot_idx, layer_idx);
                Ok(json!({ "removed": true, "slot_index": slot_idx, "layer_index": layer_idx }))
            }
            "slot_render_preview_png" => {
                let slot_idx = opt_slot(&self.project, args);
                let channel = args
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("albedo");
                let max_dim = args.get("max_dim").and_then(Value::as_u64).unwrap_or(1024) as u32;
                let out_path = PathBuf::from(req_str(args, "out_path")?);
                let (w, h) = self.render_slot_preview(slot_idx, channel, max_dim, &out_path)?;
                Ok(json!({
                    "out_path": out_path.display().to_string(),
                    "width": w,
                    "height": h,
                    "channel": channel,
                }))
            }
            "blk_add_variant" => {
                let variant_id = req_str(args, "variant_id")?.to_string();
                let old_p = args.get("old_prefix").and_then(Value::as_str).unwrap_or("");
                let new_p = args.get("new_prefix").and_then(Value::as_str).unwrap_or("");
                let base = self
                    .project
                    .variants
                    .first()
                    .cloned()
                    .ok_or_else(|| anyhow!("no base .blk variant exists in project"))?;
                let mut mappings = base.mappings;
                if !old_p.is_empty() && !new_p.is_empty() {
                    for m in &mut mappings {
                        if let Some(rest) = m.from.strip_prefix(old_p) {
                            m.from = format!("{new_p}{rest}");
                        }
                    }
                }
                self.project.variants.push(VariantTarget {
                    variant_id: variant_id.clone(),
                    skin_name: base.skin_name,
                    mappings,
                });
                Ok(json!({
                    "variant_id": variant_id,
                    "total_variants": self.project.variants.len(),
                }))
            }
            "project_undo" => Ok(json!({ "undone": self.project.undo() })),
            "project_redo" => Ok(json!({ "redone": self.project.redo() })),
            "export_userskins" => {
                let out_dir = PathBuf::from(req_str(args, "out_dir")?);
                let opts = parse_export_options(args)?;
                let files = self.project.export_to_userskins(&out_dir, opts)?;
                let list: Vec<String> =
                    files.into_iter().map(|p| p.display().to_string()).collect();
                Ok(json!({ "exported_files": list }))
            }
            "export_wt_live_zip" => {
                let out_zip = PathBuf::from(req_str(args, "out_zip")?);
                let opts = parse_export_options(args)?;
                let count = self.project.export_wt_live_zip(&out_zip, opts)?;
                Ok(json!({
                    "out_zip": out_zip.display().to_string(),
                    "file_count": count,
                }))
            }
            other => bail!("unknown tool `{other}`"),
        }
    }

    /// Summarize the entire session state as structured JSON for an agent.
    pub fn state_json(&self) -> Value {
        let p = &self.project;
        let slots: Vec<Value> = p
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let layers: Vec<Value> = s
                    .layers
                    .iter()
                    .enumerate()
                    .map(|(li, l)| {
                        let kind = match &l.kind {
                            SkinLayerKind::Paint { .. } => "paint",
                            SkinLayerKind::Decal { .. } => "decal_uv",
                            SkinLayerKind::ProjectedDecal3D { .. } => "decal_3d",
                            SkinLayerKind::ProceduralCamo { .. } => "procedural_camo",
                            SkinLayerKind::SmartWeathering { .. } => "smart_weathering",
                        };
                        json!({
                            "index": li,
                            "name": l.name,
                            "kind": kind,
                            "visible": l.visible,
                            "opacity": l.opacity,
                        })
                    })
                    .collect();
                json!({
                    "index": i,
                    "id": s.id,
                    "label": s.label,
                    "part": format!("{:?}", s.part),
                    "role": format!("{:?}", s.role),
                    "width": s.width,
                    "height": s.height,
                    "color_filename": s.color_filename,
                    "normal_filename": s.normal_filename,
                    "preserve_factory_normals": s.preserve_factory_normals,
                    "is_stock_accessory": s.is_stock_accessory,
                    "has_baked_maps": s.baked_maps.is_some(),
                    "layers": layers,
                })
            })
            .collect();

        let variants: Vec<Value> = p
            .variants
            .iter()
            .map(|v| {
                json!({
                    "variant_id": v.variant_id,
                    "mapping_count": v.mappings.len(),
                })
            })
            .collect();

        json!({
            "title": p.title,
            "vehicle_kind": format!("{:?}", p.vehicle_kind),
            "mesh_label": p.mesh_label,
            "mesh_triangles": p.mesh.triangle_count(),
            "mesh_materials": p.mesh.materials,
            "material_to_slot": p.material_to_slot,
            "active_slot": p.active_slot,
            "can_undo": p.can_undo(),
            "can_redo": p.can_redo(),
            "camo_preview": p.camo_preview,
            "slots": slots,
            "variants": variants,
        })
    }

    fn render_slot_preview(
        &self,
        slot_idx: usize,
        channel: &str,
        max_dim: u32,
        out_path: &Path,
    ) -> Result<(u32, u32)> {
        let slot = self
            .project
            .slots
            .get(slot_idx)
            .ok_or_else(|| anyhow!("invalid slot_index {slot_idx}"))?;
        let scale = (slot.width.max(slot.height) as f32 / max_dim.max(32) as f32).max(1.0);
        let pw = ((slot.width as f32 / scale).round() as u32).max(1);
        let ph = ((slot.height as f32 / scale).round() as u32).max(1);
        let sw = slot.width as usize;
        let sh = slot.height as usize;

        let mut raw = Vec::with_capacity((pw as usize) * (ph as usize) * 4);
        for y in 0..ph as usize {
            let sy = (y * sh / ph as usize).min(sh - 1);
            for x in 0..pw as usize {
                let sx = (x * sw / pw as usize).min(sw - 1);
                let i = (sy * sw + sx) * 4;
                let px = match channel {
                    "albedo" => [
                        slot.composited_albedo_rgba[i],
                        slot.composited_albedo_rgba[i + 1],
                        slot.composited_albedo_rgba[i + 2],
                        255,
                    ],
                    "camo_mask" => {
                        let a = slot.composited_albedo_rgba[i + 3];
                        [a, a, a, 255]
                    }
                    "roughness" => {
                        let r = slot.composited_mr_rgba[i + 1];
                        [r, r, r, 255]
                    }
                    "metallic" => {
                        let m = slot.composited_mr_rgba[i + 2];
                        [m, m, m, 255]
                    }
                    "normal_gl" => [
                        slot.composited_normal_gl_rgba[i],
                        slot.composited_normal_gl_rgba[i + 1],
                        slot.composited_normal_gl_rgba[i + 2],
                        255,
                    ],
                    other => bail!("unknown preview channel `{other}`"),
                };
                raw.extend_from_slice(&px);
            }
        }

        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let img =
            RgbaImage::from_raw(pw, ph, raw).ok_or_else(|| anyhow!("invalid preview buffer"))?;
        img.save_with_format(out_path, ImageFormat::Png)?;
        Ok((pw, ph))
    }

    /// Handle a single MCP JSON-RPC 2.0 request line, returning `Some(response)` for requests with an `id`.
    pub fn handle_jsonrpc_message(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no `id` and expect no response
        if id.is_none() {
            return None;
        }
        let id = id.unwrap_or(Value::Null);

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "wt-skincraft",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": Self::tool_definitions() }
            }),
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let tool_args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.call_tool(tool_name, &tool_args) {
                    Ok(result) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&result).unwrap_or_default()
                            }],
                            "isError": false
                        }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": format!("Error: {e:#}")
                            }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {method}")
                }
            }),
        };
        Some(response)
    }
}

/// Run the MCP JSON-RPC 2.0 server over line-delimited stdio (standard MCP stdio transport).
pub fn serve_mcp_stdio<R: BufRead, W: Write>(reader: R, mut writer: W) -> Result<()> {
    let mut session = AgentSession::new();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(writer, "{err}")?;
                writer.flush()?;
                continue;
            }
        };
        if let Some(resp) = session.handle_jsonrpc_message(&msg) {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// One step inside a headless JSON automation recipe (`wt-skincraft-cli run-script`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptStep {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

/// Execute a JSON array of [`ScriptStep`] commands headlessly and return each step's JSON result.
pub fn run_script_file(path: &Path) -> Result<Vec<Value>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading automation script `{}`", path.display()))?;
    let steps: Vec<ScriptStep> = serde_json::from_str(&raw)?;
    let mut session = AgentSession::new();
    let mut results = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let res = session
            .call_tool(&step.tool, &step.args)
            .with_context(|| format!("script step {idx} (`{}`)", step.tool))?;
        results.push(json!({ "step": idx, "tool": step.tool, "result": res }));
    }
    Ok(results)
}

fn tool_def(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing string argument `{key}`"))
}

fn req_u64(args: &Value, key: &str) -> Result<u64> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("missing integer argument `{key}`"))
}

fn opt_slot(project: &SkinProject, args: &Value) -> usize {
    args.get("slot_index")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(project.active_slot)
}

fn parse_vec2(v: &Value) -> Result<Vec2> {
    let arr = v
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| anyhow!("expected 2-element number array"))?;
    Ok(Vec2::new(
        arr[0].as_f64().ok_or_else(|| anyhow!("invalid f32"))? as f32,
        arr[1].as_f64().ok_or_else(|| anyhow!("invalid f32"))? as f32,
    ))
}

fn parse_vec3(v: &Value) -> Result<Vec3> {
    let arr = v
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or_else(|| anyhow!("expected 3-element number array"))?;
    Ok(Vec3::new(
        arr[0].as_f64().ok_or_else(|| anyhow!("invalid f32"))? as f32,
        arr[1].as_f64().ok_or_else(|| anyhow!("invalid f32"))? as f32,
        arr[2].as_f64().ok_or_else(|| anyhow!("invalid f32"))? as f32,
    ))
}

fn parse_rgba_opt(v: &Value) -> Option<[u8; 4]> {
    let arr = v.as_array()?;
    if arr.len() != 3 && arr.len() != 4 {
        return None;
    }
    let r = arr[0].as_u64()?.min(255) as u8;
    let g = arr[1].as_u64()?.min(255) as u8;
    let b = arr[2].as_u64()?.min(255) as u8;
    let a = if arr.len() == 4 {
        arr[3].as_u64()?.min(255) as u8
    } else {
        255
    };
    Some([r, g, b, a])
}

fn parse_text_style(args: &Value) -> TextStyle {
    let mut style = TextStyle::default();
    if let Some(f) = args.get("font").and_then(Value::as_str) {
        style.font = f.to_string();
    }
    if let Some(sz) = args.get("font_size_px").and_then(Value::as_f64) {
        style.font_size_px = sz as f32;
    }
    if let Some(c) = args.get("fill_color").and_then(parse_rgba_opt) {
        style.fill_color = c;
    }
    if let Some(c) = args.get("outline_color").and_then(parse_rgba_opt) {
        style.outline_color = c;
    }
    if let Some(w) = args.get("outline_width_px").and_then(Value::as_f64) {
        style.outline_width_px = w as f32;
    }
    if let Some(c) = args.get("shadow_color").and_then(parse_rgba_opt) {
        style.shadow_color = c;
    }
    if let Some(off) = args
        .get("shadow_offset_px")
        .and_then(|v| parse_vec2(v).ok())
    {
        style.shadow_offset_px = off.to_array();
    }
    if let Some(ls) = args.get("letter_spacing_px").and_then(Value::as_f64) {
        style.letter_spacing_px = ls as f32;
    }
    if let Some(it) = args.get("italic_deg").and_then(Value::as_f64) {
        style.italic_deg = it as f32;
    }
    if let Some(al) = args.get("align").and_then(Value::as_str) {
        style.align = TextAlign::from_str_name(al);
    }
    style
}

fn parse_rgb(v: &Value) -> Result<[u8; 3]> {
    let arr = v
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or_else(|| anyhow!("expected 3-element RGB u8 array"))?;
    Ok([
        arr[0]
            .as_u64()
            .ok_or_else(|| anyhow!("invalid u8"))?
            .min(255) as u8,
        arr[1]
            .as_u64()
            .ok_or_else(|| anyhow!("invalid u8"))?
            .min(255) as u8,
        arr[2]
            .as_u64()
            .ok_or_else(|| anyhow!("invalid u8"))?
            .min(255) as u8,
    ])
}

fn parse_brush(args: &Value) -> Result<BrushSettings> {
    let mut b = BrushSettings::default();
    if let Some(r) = args.get("radius_uv").and_then(Value::as_f64) {
        b.radius_uv = r as f32;
    }
    if let Some(h) = args.get("hardness").and_then(Value::as_f64) {
        b.hardness = h as f32;
    }
    if let Some(op) = args.get("opacity").and_then(Value::as_f64) {
        b.opacity = op as f32;
    }
    if let Some(c) = args.get("color") {
        b.paint_color = true;
        b.color = parse_rgb(c)?;
    } else {
        b.paint_color = false;
    }
    if let Some(r) = args.get("roughness").and_then(Value::as_u64) {
        b.paint_roughness = true;
        b.roughness = r.min(255) as u8;
    }
    if let Some(m) = args.get("metallic").and_then(Value::as_u64) {
        b.paint_metallic = true;
        b.metallic = m.min(255) as u8;
    }
    if let Some(cp) = args.get("camo_passthrough").and_then(Value::as_u64) {
        b.paint_camo_mask = true;
        b.camo_passthrough = cp.min(255) as u8;
    } else {
        b.paint_camo_mask = false;
    }
    Ok(b)
}

fn parse_export_options(args: &Value) -> Result<ExportOptions> {
    let fmt = match args
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("dds_bc3")
    {
        "dds_bc3" => ExportFormat::DdsBc3,
        "dds_bc7" => ExportFormat::DdsBc7,
        "tga32" => ExportFormat::Tga32,
        "png32" => ExportFormat::Png32,
        other => bail!("unknown export format `{other}`"),
    };
    let generate_mipmaps = args
        .get("generate_mipmaps")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok(ExportOptions {
        format: fmt,
        generate_mipmaps,
        high_quality: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_jsonrpc_edit_and_preview_flow() {
        let preview_path = std::env::temp_dir().join("wt_mcp_test_preview.png");
        let input = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"project_new_preview","arguments":{"title":"agent_test","size":32}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"paint_uv_stroke","arguments":{"points":[[0.5,0.5]],"radius_uv":0.2,"color":[240,40,30],"camo_passthrough":0}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"slot_render_preview_png","arguments":{"channel":"albedo","out_path": preview_path.display().to_string()}}}),
        );

        let mut out = Vec::new();
        serve_mcp_stdio(input.as_bytes(), &mut out).expect("serve mcp");
        let lines: Vec<Value> = String::from_utf8(out)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json"))
            .collect();

        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "wt-skincraft");
        assert!(lines[1]["result"]["tools"].as_array().unwrap().len() >= 18);
        assert_eq!(lines[3]["result"]["isError"], false);
        assert_eq!(lines[4]["result"]["isError"], false);
        assert!(preview_path.exists());
        let _ = std::fs::remove_file(&preview_path);
    }
}
