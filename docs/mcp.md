# WT-SkinCraft MCP Server (AI Agent Automation)

Like the Craft App Suite (`PhotoCraft`, `TextureCraft`), **WT-SkinCraft** includes a native **Model Context Protocol (MCP)** server (`wt-skincraft-cli mcp`) over JSON-RPC 2.0 stdio so AI agents can inspect, paint, project decals, add procedural camo & weathering, visually verify results via PNG previews, and export War Thunder skins from natural-language prompts.

---

## Setup

### 1. Build the release binary (recommended for instant MCP startup)
```bash
cargo build --release -p wt-skincraft-cli
```
Binary path:
- **macOS:** `/path/to/WT-CustomSkinEditor/target/release/wt-skincraft-cli`
- **Windows:** `C:\path\to\WT-CustomSkinEditor\target\release\wt-skincraft-cli.exe`

### 2. Register in Your MCP Client (Antigravity / Claude Code / Cursor / Gemini CLI)
Add to your MCP config (or use the repository's [.mcp.json](../.mcp.json)):

```json
{
  "mcpServers": {
    "wt-skincraft": {
      "command": "/absolute/path/to/WT-CustomSkinEditor/target/release/wt-skincraft-cli",
      "args": ["mcp"]
    }
  }
}
```

---

## Available MCP Tools (25)

| Category | Tool | What It Does |
| :--- | :--- | :--- |
| **Project** | `project_open_skin` | Open a WT Live / `UserSkins` folder (`.blk` + `.dds`/`.tga`) |
| | `project_new_preview` | Start a clean starter project (`title`, `size`) |
| | `project_open_wtskin` / `project_save_wtskin` | Load or save portable `.wtskin` project archives |
| | `project_get_state` | Read full JSON state (mesh, material bindings, slots, layers, variants, undo state) |
| | `project_undo` / `project_redo` | Step backward or forward through edit history |
| **3D Mesh** | `mesh_attach_vehicle` | Attach `.wtveh`, `.glb`, `.gltf`, or `.obj` 3D vehicle mesh |
| | `mesh_rebind_material` | Bind a mesh `material_index` to any `slot_index` |
| | `mesh_bake_maps` | Bake AO, Curvature, World Height, Up-Normal & World-Space Position/Normal maps |
| | `mesh_raycast` | Cast a 3D ray (`origin`, `dir`) and return hit slot, world position, surface normal & UV |
| **Painting** | `paint_uv_stroke` | Paint a multi-point PBR brush stroke in UV space (`color`, `roughness`, `metallic`, `camo_passthrough`) |
| | `paint_3d_ray` | Paint in 3D via raycast (`origin`, `dir`, `symmetry_x`) |
| **Decals** | `decal_stamp_uv` | Stamp a PNG/WEBP/TGA/JPG decal in 2D UV space (`block_tank_camo`, `override_roughness`, `override_metallic`) |
| | `decal_project_3d` | Project a decal in true 3D frustum space across UV seams & parts (`mirror_x`, `span_all_parts`, `override_roughness`, `override_metallic`) |
| **Vector Text** | `text_stamp_uv` | Render crisp outlined vector text (`skrifa` + `tiny-skia`) and stamp it as a 2D UV layer |
| | `text_project_3d` | Render crisp outlined vector text and project it in 3D (`font`, `font_size_px`, `fill_color`, `outline_color`, `outline_width_px`, `letter_spacing_px`, `italic_deg`, `height_m` aspect-lock) |
| **Camo & Weathering** | `camo_add_procedural` | Add `splinter`, `three_tone`, `ambush`, `winter`, or `digital` camo (`triplanar_3d` supported) |
| | `weathering_add_smart` | Add `edge_chipping`, `crevice_grime`, `lower_hull_mud`, or `top_dust_snow` |
| **Layers & BLK** | `layer_set_props` / `layer_remove` | Toggle visibility/opacity or delete layers (syncs linked cross-part 3D decals) |
| | `blk_add_variant` | Clone primary `.blk` variant with a prefix rewrite for sibling vehicles |
| **Inspect & Export** | `slot_render_preview_png` | Render `albedo`, `camo_mask`, `roughness`, `metallic`, or `normal_gl` PNG for agent visual verification |
| | `export_userskins` | Export `dds_bc3`, `dds_bc7`, `tga32`, or `png32` + multi-variant `.blk` files |
| | `export_wt_live_zip` | Package a ready-to-upload WT Live `.zip` bundle |

---

## Headless Batch Scripts (`run-script`)

You can also run repeatable JSON tool recipes without an MCP client:

```bash
./target/release/wt-skincraft-cli run-script recipe.json
```

Example `recipe.json`:
```json
[
  { "tool": "project_open_skin", "args": { "path": "./MyTankSkin" } },
  { "tool": "mesh_attach_vehicle", "args": { "path": "./germ_leopard_2a6.wtveh" } },
  { "tool": "camo_add_procedural", "args": { "preset": "three_tone", "scale": 5.5, "triplanar_3d": true, "opacity": 0.9 } },
  { "tool": "weathering_add_smart", "args": { "kind": "edge_chipping", "intensity": 0.85 } },
  { "tool": "weathering_add_smart", "args": { "kind": "lower_hull_mud", "intensity": 0.7 } },
  { "tool": "text_project_3d", "args": { "text": "204", "font": "impact", "outline_width_px": 16, "origin": [0.0, 2.0, 5.0], "dir": [0.0, 0.0, -1.0], "height_m": 0.35 } },
  { "tool": "slot_render_preview_png", "args": { "channel": "albedo", "out_path": "./preview.png" } },
  { "tool": "export_userskins", "args": { "out_dir": "./out_userskin", "format": "dds_bc3", "generate_mipmaps": true } }
]
```
