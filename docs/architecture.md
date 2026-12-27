# Architecture

WT-SkinCraft is organized as a strict layered Rust workspace (Edition 2024) with `#![forbid(unsafe_code)]` enforced workspace-wide.

---

## Crate Dependency DAG

```text
L0  wt-blk            Lossless .blk AST, multi-variant parser, role/part inference, validator
    wt-dds            DXT5/BC3/BC7 DDS (+ mipmaps), TGA32, PNG/WEBP/JPG texture I/O

L1  wt-dagor-pbr      Dagor _c/_n <-> standard PBR transcoding + RNM normal blending
    wt-model-bridge   wt-unpack wrapper, vehicle pack discovery/filtering, .wtveh pack & .glb/.obj loader

L2  wt-project        SkinProject, TextureSlot, non-destructive layers, Arc<RgbaTexture> decals,
                      BakedMeshMaps (AO/Curvature/Height/WorldPos), skrifa + tiny-skia vector text,
                      3D raycast painting, frustum decal projection, .wtskin & UserSkins export

L3  wt-viewport       wgpu 30 Dagor PBR + Live Tank Camo Compositor + full CPU mipmap pyramids
    wt-automation     Headless JSON-RPC 2.0 MCP server (25 tools) + batch script runner

L4  apps/wt-skincraft       eframe / egui / craft-libs native desktop studio (Metal / DX12 / Vulkan)
    apps/wt-skincraft-cli   CLI utilities (list-vehicles, pack-vehicle, inspect, unpack, mcp, run-script)
```

---

## Upstream Non-Fork Policy

WT-SkinCraft composes open-source Rust libraries at **pinned Git revisions** in root `Cargo.toml` without maintaining forks:
- [`storytold/texturecraft`](https://github.com/storytold/texturecraft) — `texturecraft-geom` (meshes, BVH raycasting, `OrbitCamera`, MikkTSpace tangents)
- [`storytold/craft-libs`](https://github.com/storytold/craft-libs) — `craft` UI design primitives
- [`patodois/wt-unpack`](https://github.com/patodois/wt-unpack) — Clean-room Dagor Engine `vromfs`, `.grp`, `.dxp`, and vehicle assembly reader

---

## Key Technical Design Decisions

### Background Loading on Launch
Opening large 4K DDS folders or `170+ MB` `.wtveh` packs always runs on a background thread (`mpsc::channel`) with `ctx.request_repaint()`, keeping the UI responsive on launch (especially on macOS with iCloud-offloaded files).

### `BakedMeshMaps` & Native-4K Decal Quality (`wt-project/src/bake.rs`)
- **Texel-density priority:** Rasterization prioritizes higher `area_3d / area_uv` and skips tiny full-sheet `[0,1]×[0,1]` dummy break-cap cubes present in War Thunder DynModels.
- **2-pass UV-gutter dilation:** Extrapolates `world_pos` and `world_nrm` across island borders into `world_valid` (keeping `covered` untouched for AO and curvature).
- **Seam-aware bilinear `sample_world`:** Checks normal alignment and world-distance discontinuity (`seam_threshold`), and performs 3-corner affine parallelogram completion at UV borders so `1024×1024` baked maps interpolate smoothly to native 4K.
- **Bounding-sphere early-out (`sample_world_fast`):** Single array lookup skips ~95% of texels outside a projected decal's 3D sphere before running bilinear / 2×2 supersampled projection.

### Memory-Efficient Undo Stack (`Arc<RgbaTexture>`)
Decal and vector text layers store image data behind `Arc<RgbaTexture>`, preventing `O(N²)` deep copies of 4K/2K textures inside `UndoEntry` snapshots when stacking many layers.

### Vector Text Engine (`wt-project/src/text.rs`)
Uses `skrifa` (already in the workspace graph) to extract TrueType/OpenType glyph outlines (including variable-font `wght=700` on `Bahnschrift`) and `tiny-skia` to rasterize anti-aliased outer outlines behind solid fills and optional drop shadows, un-premultiplying back to straight-alpha RGBA.

### Hardware Mipmap Pyramid (`wt-viewport`)
`upload_rgba_texture` generates a full CPU box-filtered mipmap chain down to `1×1` for every slot texture, eliminating shimmer and aliasing on 4K liveries viewed at grazing angles.

---

## Development & Verification

```bash
# Check formatting
cargo fmt --all -- --check

# Run all workspace unit & doc tests
cargo test --workspace

# Build release binaries
cargo build --release --workspace
```

All code must compile with `unsafe_code = "forbid"` (configured in `[workspace.lints.rust]`).
