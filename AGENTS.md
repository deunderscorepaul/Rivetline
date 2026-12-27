# AGENTS.md — WT-SkinCraft

## Using WT-SkinCraft via MCP (Editing War Thunder Skins)

WT-SkinCraft ships a headless **Model Context Protocol (MCP)** JSON-RPC 2.0 server over stdio so AI agents can edit War Thunder tank and aircraft skins directly from user prompts:

```bash
# Build once for fast MCP startup
cargo build --release -p wt-skincraft-cli

# Start the MCP stdio server (also configured in .mcp.json)
./target/release/wt-skincraft-cli mcp

# List all 25 MCP tools
./target/release/wt-skincraft-cli tools
```

### Typical Agent Skin-Editing Loop
1. `project_open_skin` (or `project_open_wtskin` / `project_new_preview`)
2. `mesh_attach_vehicle` (`.wtveh`, `.glb`, `.gltf`, or `.obj`), `mesh_raycast` to probe clean surface coordinates, and `mesh_rebind_material` if needed
3. `mesh_bake_maps` (for AO/Curvature/Height smart weathering and 3D frustum decal/text projection)
4. Edit with `camo_add_procedural`, `decal_project_3d`, `decal_stamp_uv`, `text_project_3d`, `text_stamp_uv`, `paint_uv_stroke`, `paint_3d_ray`, `weathering_add_smart`, `layer_set_props`, `blk_add_variant`, `project_undo`/`project_redo`
5. Visually inspect your own work via `slot_render_preview_png` (albedo, `camo_mask`, `roughness`, `metallic`, `normal_gl`)
6. Export with `export_userskins` (`tga32` for `Alt+F9` reload or `dds_bc3` with mipmaps) or `export_wt_live_zip`

See [docs/mcp.md](docs/mcp.md) for full tool schemas and client setup.

---

## Developing This Repository

- **Safe Rust only:** `unsafe_code = "forbid"` workspace-wide.
- **No forks:** Wrap `storytold/texturecraft`, `storytold/craft-libs`, and `patodois/wt-unpack` at pinned Git revs in root `Cargo.toml`.
- **Crate layering (strict DAG):**
  - L0: `wt-blk`, `wt-dds`
  - L1: `wt-dagor-pbr`, `wt-model-bridge`
  - L2: `wt-project`
  - L3: `wt-viewport` (GPU), `wt-automation` (headless MCP)
  - L4: `apps/wt-skincraft` (GUI), `apps/wt-skincraft-cli` (CLI + MCP)
- **Dagor Engine verified channel polarities:**
  - `_n.dds`: `R` = smoothness (`255 - roughness`), `G` = DirectX normal Y (`-Y` vs OpenGL), `B` = metallic (`0` = painted dielectric, `255` = bare metal), `A` = normal X.
  - Tank `_c.dds` Alpha: `0` = block in-game camo (custom paint shows), `255` = let in-game camo bleed through.
- **Verify changes:** `cargo fmt --all && cargo test --workspace && cargo clippy --workspace --all-targets`
